use super::codex_vlm_evaluator::{CodexVlmCheckInput, CodexVlmEvaluator};
use super::preview_render::PreviewRenderBroker;
use crate::cli::{structural, vlm};
use crate::protocol::*;
use crate::session_service::{timestamp, SessionService};
use async_trait::async_trait;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[async_trait]
pub trait VlmCheckExecutor: Send + Sync {
    async fn evaluate(&self, input: CodexVlmCheckInput) -> Result<Value, String>;
    async fn recover(&self, check: &CadValidationCheck) -> Result<Value, String>;
}

#[async_trait]
impl VlmCheckExecutor for CodexVlmEvaluator {
    async fn evaluate(&self, input: CodexVlmCheckInput) -> Result<Value, String> {
        self.evaluate_check(input).await
    }
    async fn recover(&self, check: &CadValidationCheck) -> Result<Value, String> {
        self.recover_check(check).await
    }
}

pub type RefinementEnqueue = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static>;

#[cfg(test)]
#[async_trait]
pub(crate) trait CheckExecutionProbe: Send + Sync {
    async fn entered(&self, kind: CadValidationCheckKind);
}

#[derive(Clone)]
pub struct ValidationCoordinator {
    service: Arc<SessionService>,
    evaluator: Arc<dyn VlmCheckExecutor>,
    refinement_enqueue: RefinementEnqueue,
    active_batches: Arc<Mutex<HashSet<String>>>,
    active_refinements: Arc<Mutex<HashSet<String>>>,
    cwd: PathBuf,
    preview_render_broker: PreviewRenderBroker,
    #[cfg(test)]
    execution_probe: Option<Arc<dyn CheckExecutionProbe>>,
}

impl ValidationCoordinator {
    pub fn new(
        service: Arc<SessionService>,
        evaluator: Arc<dyn VlmCheckExecutor>,
        refinement_enqueue: RefinementEnqueue,
        cwd: PathBuf,
    ) -> Result<Self, String> {
        let preview_render_broker = PreviewRenderBroker::new(Arc::clone(&service));
        Self::new_with_preview_render_broker(
            service,
            evaluator,
            refinement_enqueue,
            cwd,
            preview_render_broker,
        )
    }

    pub fn new_with_preview_render_broker(
        service: Arc<SessionService>,
        evaluator: Arc<dyn VlmCheckExecutor>,
        refinement_enqueue: RefinementEnqueue,
        cwd: PathBuf,
        preview_render_broker: PreviewRenderBroker,
    ) -> Result<Self, String> {
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(format!(
                "Validation coordinator cwd is invalid: {}",
                cwd.display()
            ));
        }
        Ok(Self {
            service,
            evaluator,
            refinement_enqueue,
            active_batches: Arc::new(Mutex::new(HashSet::new())),
            active_refinements: Arc::new(Mutex::new(HashSet::new())),
            cwd,
            preview_render_broker,
            #[cfg(test)]
            execution_probe: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_execution_probe(mut self, probe: Arc<dyn CheckExecutionProbe>) -> Self {
        self.execution_probe = Some(probe);
        self
    }

    pub fn recover_startup(&self) -> Result<(), String> {
        self.service
            .normalize_validation_batches_after_process_restart()?;
        for session in self
            .service
            .list_sessions_for_input(ListCadSessionsInput {
                include_archived: true,
                query: None,
            })?
            .sessions
        {
            for batch in self.service.list_validation_batches(&session.id)? {
                let revision = self
                    .service
                    .get_revision(&batch.session_id, &batch.revision_id)?;
                if revision.source_language == CadSourceLanguage::Openscad {
                    eprintln!(
                        "[cadgen-ax:validation] batch_id={} retained without recovery because OpenSCAD revision {} is read-only",
                        batch.id, batch.revision_id
                    );
                    continue;
                }
                if batch.settled_at.is_some() {
                    if batch.effects_applied_at.is_none() {
                        self.apply_settled_effects(&batch)?;
                    }
                    continue;
                }
                let owner = self
                    .service
                    .get_agent_run(&batch.session_id, &batch.run_id)?
                    .ok_or_else(|| {
                        format!(
                            "Validation batch {} references missing agent run {}.",
                            batch.id, batch.run_id
                        )
                    })?;
                if matches!(
                    owner.status,
                    CadAgentRunStatus::Failed | CadAgentRunStatus::Cancelled
                ) {
                    continue;
                }
                if let Some(token) = batch.settlement_claimed_at.as_deref() {
                    self.service.release_validation_batch_settlement(
                        &session.id,
                        &batch.id,
                        token,
                    )?;
                }
                let checks = self
                    .service
                    .list_validation_checks(&session.id, &batch.id)?;
                for check in checks.iter().filter(|check| {
                    check.status == CadValidationCheckStatus::Running
                        && check.kind != CadValidationCheckKind::Vlm
                }) {
                    self.service
                        .reset_validation_check_for_recovery(&session.id, &check.id)?;
                }
                if checks.iter().all(check_terminal) {
                    self.try_settle_batch(&session.id, &batch.id)?;
                } else {
                    self.enqueue(batch)?;
                }
            }
        }
        Ok(())
    }

    pub fn enqueue_run(&self, session_id: &str, run_id: &str) -> Result<usize, String> {
        let run = self
            .service
            .get_agent_run(session_id, run_id)?
            .ok_or_else(|| format!("Agent run not found: {run_id}"))?;
        let batches = self
            .service
            .list_validation_batches(session_id)?
            .into_iter()
            .filter(|batch| batch.run_id == run_id)
            .collect::<Vec<_>>();
        if !batches.is_empty() && run.output_revision_id.is_none() {
            return Err(format!(
                "Agent run {run_id} has finalized validation input but no output revision."
            ));
        }
        let mut enqueued = 0;
        for batch in batches {
            if batch.settled_at.is_some() {
                if batch.effects_applied_at.is_none() {
                    self.apply_settled_effects(&batch)?;
                }
            } else {
                self.enqueue(batch)?;
                enqueued += 1;
            }
        }
        Ok(enqueued)
    }

    pub fn enqueue(&self, batch: CadValidationBatch) -> Result<(), String> {
        let revision = self
            .service
            .get_revision(&batch.session_id, &batch.revision_id)?;
        if revision.source_language == CadSourceLanguage::Openscad {
            return Err(format!(
                "OpenSCAD revision {} is read-only; validation cannot be executed or regenerated.",
                batch.revision_id
            ));
        }
        if !matches!(
            batch.status,
            CadValidationBatchStatus::Queued | CadValidationBatchStatus::Running
        ) || batch.settled_at.is_some()
        {
            return Err(format!(
                "Only an unsettled queued/running batch can be enqueued: {}",
                batch.id
            ));
        }
        let mut active = self
            .active_batches
            .lock()
            .map_err(|_| "Validation active-batch lock is poisoned.".to_string())?;
        if !active.insert(batch.id.clone()) {
            return Ok(());
        }
        drop(active);
        let coordinator = self.clone();
        tauri::async_runtime::spawn(async move {
            let id = batch.id.clone();
            let result = coordinator.execute_batch(batch).await;
            if let Ok(mut active) = coordinator.active_batches.lock() {
                active.remove(&id);
            }
            if let Err(error) = result {
                let error = redact_validation_error_paths(
                    &error,
                    &coordinator.cwd,
                    coordinator.service.app_data_dir(),
                );
                eprintln!("[cadgen-ax:validation] batch_id={id} error={error}");
            }
        });
        Ok(())
    }

    async fn execute_batch(&self, batch: CadValidationBatch) -> Result<(), String> {
        let checks = self
            .service
            .list_validation_checks(&batch.session_id, &batch.id)?;
        if checks.len() != 3 {
            return Err(format!(
                "Validation batch {} does not have exactly three checks.",
                batch.id
            ));
        }
        let structural = required_check(&checks, CadValidationCheckKind::Structural)?.clone();
        let dfm = required_check(&checks, CadValidationCheckKind::Dfm)?.clone();
        let vlm = required_check(&checks, CadValidationCheckKind::Vlm)?.clone();
        let (a, b, c) = tokio::join!(
            self.execute_blocking_check(batch.clone(), structural),
            self.execute_blocking_check(batch.clone(), dfm),
            self.execute_vlm_check(batch.clone(), vlm),
        );
        for result in [a, b, c] {
            result?;
        }
        self.try_settle_batch(&batch.session_id, &batch.id)
    }

    async fn execute_blocking_check(
        &self,
        batch: CadValidationBatch,
        check: CadValidationCheck,
    ) -> Result<(), String> {
        #[cfg(test)]
        if let Some(probe) = &self.execution_probe {
            probe.entered(check.kind.clone()).await;
        }
        if check_terminal(&check) {
            return Ok(());
        }
        let check = if check.status == CadValidationCheckStatus::Running {
            self.service
                .reset_validation_check_for_recovery(&check.session_id, &check.id)?
        } else {
            check
        };
        match skipped_dfm_report(&batch, &check) {
            Ok(Some(report)) => {
                return self
                    .service
                    .skip_validation_check(&check.session_id, &check.id, report)
                    .map(|_| ());
            }
            Ok(None) => {}
            Err(error) => {
                return self
                    .service
                    .fail_validation_check(&check.session_id, &check.id, error)
                    .map(|_| ());
            }
        }
        let running = self
            .service
            .start_validation_check(&check.session_id, &check.id)?;
        let service = Arc::clone(&self.service);
        let app_data_dir = self.service.app_data_dir().to_path_buf();
        let result = match tokio::task::spawn_blocking(move || {
            run_blocking_check(service, &app_data_dir, &batch, &running)
        })
        .await
        {
            Ok(result) => result,
            Err(error) => Err(format!("Validation blocking task join failed: {error}")),
        };
        self.persist_check_result(&check, result)
    }

    async fn execute_vlm_check(
        &self,
        batch: CadValidationBatch,
        check: CadValidationCheck,
    ) -> Result<(), String> {
        #[cfg(test)]
        if let Some(probe) = &self.execution_probe {
            probe.entered(check.kind.clone()).await;
        }
        if check_terminal(&check) {
            return Ok(());
        }
        let result: Result<Value, String> = if check.status == CadValidationCheckStatus::Running {
            self.evaluator.recover(&check).await
        } else {
            let prepare = async {
                let app_data_dir = self.service.app_data_dir().to_path_buf();
                reject_retired_native_renderer(&check.input_contract)?;
                let image = self
                    .render_preview_for_check(&batch, &check)
                    .await
                    .map_err(|error| format!("VLM render failed: {error}"))?;
                let path = artifact_path(&app_data_dir, &image)?;
                let evaluation_check =
                    vlm_evaluation_snapshot(&batch, &check, &image, &app_data_dir)?;
                self.evaluator
                    .evaluate(CodexVlmCheckInput {
                        check: evaluation_check,
                        rendered_image_path: path,
                        cwd: self.cwd.clone(),
                        app_data_dir,
                    })
                    .await
            };
            prepare.await
        };
        match result {
            Ok(report) => {
                let current = self
                    .service
                    .get_validation_check(&check.session_id, &check.id)?
                    .ok_or_else(|| format!("Validation check not found: {}", check.id))?;
                if current.status != CadValidationCheckStatus::Running {
                    return self
                        .service
                        .fail_validation_check(
                            &check.session_id,
                            &check.id,
                            "VLM returned before its turn was bound.".into(),
                        )
                        .map(|_| ());
                }
                match validate_vlm_check_report(&batch, &current, report) {
                    Ok(validated) => {
                        if !validated.passed {
                            if let Err(error) = ensure_rejection_has_actionable_issue(
                                &current.kind,
                                &validated.report,
                            ) {
                                return self
                                    .service
                                    .fail_validation_check(
                                        &check.session_id,
                                        &check.id,
                                        format!("VLM rejection report is not actionable: {error}"),
                                    )
                                    .map(|_| ());
                            }
                        }
                        self.service
                            .complete_validation_check(
                                &check.session_id,
                                &check.id,
                                validated.report,
                                validated.passed,
                            )
                            .map(|_| ())
                    }
                    Err(error) => self
                        .service
                        .fail_validation_check(
                            &check.session_id,
                            &check.id,
                            format!("VLM report contract validation failed: {error}"),
                        )
                        .map(|_| ()),
                }
            }
            Err(error) => self
                .service
                .fail_validation_check(
                    &check.session_id,
                    &check.id,
                    format!("VLM evaluation execution failed: {error}"),
                )
                .map(|_| ()),
        }
    }

    async fn render_preview_for_check(
        &self,
        batch: &CadValidationBatch,
        check: &CadValidationCheck,
    ) -> Result<CadArtifact, String> {
        frozen_vlm_request(self.service.as_ref(), batch, check)?;
        verify_stl_contract(&check.input_contract)?;
        verify_preview_renderer_contract(&check.input_contract)?;
        let source: CadArtifact = serde_json::from_value(
            check
                .input_contract
                .pointer("/stl/artifact")
                .cloned()
                .ok_or_else(|| "VLM input missing STL artifact.".to_string())?,
        )
        .map_err(|error| format!("VLM STL artifact contract is invalid: {error}"))?;
        let preview: CadArtifact = serde_json::from_value(
            check
                .input_contract
                .pointer("/renderer/previewArtifact")
                .cloned()
                .ok_or_else(|| {
                    "VLM MeshPreview renderer is missing previewArtifact.".to_string()
                })?,
        )
        .map_err(|error| format!("VLM preview artifact contract is invalid: {error}"))?;
        self.preview_render_broker.enqueue(
            &batch.session_id,
            &batch.revision_id,
            &source,
            &preview,
        )?;
        self.preview_render_broker
            .wait_for_render(&source.id, std::time::Duration::from_secs(120))
            .await
    }

    fn persist_check_result(
        &self,
        check: &CadValidationCheck,
        result: Result<(Value, bool), String>,
    ) -> Result<(), String> {
        match result {
            Ok((report, passed)) => {
                if !passed {
                    if let Err(error) = ensure_rejection_has_actionable_issue(&check.kind, &report)
                    {
                        return self
                            .service
                            .fail_validation_check(
                                &check.session_id,
                                &check.id,
                                format!("Validation rejection report is not actionable: {error}"),
                            )
                            .map(|_| ());
                    }
                }
                self.service
                    .complete_validation_check(&check.session_id, &check.id, report, passed)
                    .map(|_| ())
            }
            Err(error) => self
                .service
                .fail_validation_check(&check.session_id, &check.id, error)
                .map(|_| ()),
        }
    }

    fn try_settle_batch(&self, session_id: &str, batch_id: &str) -> Result<(), String> {
        let Some(claimed) = self
            .service
            .try_claim_validation_batch_settlement(session_id, batch_id)?
        else {
            return Ok(());
        };
        let token = claimed
            .settlement_claimed_at
            .clone()
            .ok_or_else(|| "Claimed validation batch has no claim token.".to_string())?;
        let checks = self.service.list_validation_checks(session_id, batch_id)?;
        let failed = checks
            .iter()
            .any(|check| check.status == CadValidationCheckStatus::Failed);
        let aggregate = if failed {
            None
        } else {
            Some(build_aggregate(&claimed, &checks)?)
        };
        let status = if failed {
            CadValidationBatchStatus::Failed
        } else {
            CadValidationBatchStatus::Succeeded
        };
        let settled = self
            .service
            .settle_validation_batch(session_id, batch_id, &token, status, aggregate)?;
        self.apply_settled_effects(&settled)
    }

    fn apply_settled_effects(&self, batch: &CadValidationBatch) -> Result<(), String> {
        if batch.effects_applied_at.is_some() {
            return Ok(());
        }
        let Some(claimed) = self
            .service
            .try_claim_validation_batch_effects(&batch.session_id, &batch.id)?
        else {
            return Ok(());
        };
        let batch = &claimed;
        let effect_claim = required_effect_claim(batch)?;
        let checks = self
            .service
            .list_validation_checks(&batch.session_id, &batch.id)?;
        if !self.is_latest(batch)? {
            self.service.mark_validation_batch_effects_applied(
                &batch.session_id,
                &batch.id,
                effect_claim,
            )?;
            return Ok(());
        }
        let effect_run = self
            .service
            .get_agent_run(&batch.session_id, &batch.run_id)?
            .ok_or_else(|| format!("Agent run not found: {}", batch.run_id))?;
        if matches!(
            effect_run.status,
            CadAgentRunStatus::Completed | CadAgentRunStatus::Failed | CadAgentRunStatus::Cancelled
        ) {
            self.service.mark_validation_batch_effects_applied(
                &batch.session_id,
                &batch.id,
                effect_claim,
            )?;
            return Ok(());
        }
        if batch.status == CadValidationBatchStatus::Failed {
            let error = checks
                .iter()
                .filter_map(|check| {
                    check.error.as_ref().map(|_| {
                        format!(
                            "{:?}: {}",
                            check.kind,
                            super::contract::public_validation_error(&check.kind)
                        )
                    })
                })
                .collect::<Vec<_>>()
                .join("; ");
            if error.is_empty() {
                return Err("Failed validation batch has no operational check error.".into());
            }
            self.service.update_agent_run(&batch.session_id, &batch.run_id, Some(CadAgentRunStatus::Failed), Some(None), Some(error.clone()), None, Some(json!({"validationBatchId": batch.id, "operationalFailure": true, "error": error})))?;
            self.service.mark_validation_batch_effects_applied(
                &batch.session_id,
                &batch.id,
                effect_claim,
            )?;
            return Ok(());
        }
        let aggregate = batch
            .aggregate_report
            .clone()
            .ok_or_else(|| "Succeeded validation batch has no aggregate report.".to_string())?;
        let passed = aggregate
            .get("passed")
            .and_then(Value::as_bool)
            .ok_or_else(|| "Aggregate report passed is missing.".to_string())?;
        let structural = required_check(&checks, CadValidationCheckKind::Structural)?
            .report
            .clone()
            .ok_or_else(|| "Structural report missing.".to_string())?;
        let dfm_check = required_check(&checks, CadValidationCheckKind::Dfm)?;
        let dfm = dfm_check
            .report
            .clone()
            .ok_or_else(|| "DFM report missing.".to_string())?;
        let vlm = required_check(&checks, CadValidationCheckKind::Vlm)?
            .report
            .clone()
            .ok_or_else(|| "VLM report missing.".to_string())?;
        if let Some(profile_hash) = dfm.get("profileHash").and_then(Value::as_str) {
            self.service.update_artifact_profile_hash(
                &batch.session_id,
                &batch.artifact_id,
                profile_hash,
            )?;
        }
        let existing = self
            .service
            .get_session_state(&batch.session_id)?
            .workflow
            .outer_iterations
            .into_iter()
            .any(|iteration| iteration.id == format!("validation-batch-{}", batch.id));
        if !existing {
            let iteration = self
                .service
                .get_session_state(&batch.session_id)?
                .workflow
                .outer_iterations
                .iter()
                .filter(|item| item.run_id == batch.run_id)
                .map(|item| item.iteration)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| "Outer iteration overflow.".to_string())?;
            self.service.save_workflow_outer_iteration(
                &batch.session_id,
                CadWorkflowOuterIteration {
                    id: format!("validation-batch-{}", batch.id),
                    run_id: batch.run_id.clone(),
                    iteration,
                    revision_id: Some(batch.revision_id.clone()),
                    structural_report: structural,
                    dfm_report: (dfm_check.status != CadValidationCheckStatus::Skipped)
                        .then_some(dfm),
                    vlm_report: Some(vlm),
                    failure_report: aggregate
                        .get("failureReport")
                        .filter(|v| !v.is_null())
                        .cloned(),
                    passed,
                    created_at: timestamp(),
                },
            )?;
        }
        if passed {
            self.service.update_agent_run(
                &batch.session_id,
                &batch.run_id,
                Some(CadAgentRunStatus::Completed),
                Some(None),
                None,
                None,
                Some(json!({"validationBatchId":batch.id,"passed":true})),
            )?;
        } else {
            let current = self
                .service
                .get_agent_run(&batch.session_id, &batch.run_id)?
                .ok_or_else(|| format!("Agent run not found: {}", batch.run_id))?;
            if batch.refinement_requested_at.is_some() && current.external_turn_id.is_some() {
                self.service.bind_validation_batch_refinement(
                    &batch.session_id,
                    &batch.id,
                    effect_claim,
                )?;
                return Ok(());
            }
            if batch.refinement_requested_at.is_none() {
                self.service.prepare_agent_run_validation_batch_refinement(
                    &batch.session_id,
                    &batch.run_id,
                    &batch.id,
                )?;
                self.service.request_validation_batch_refinement(
                    &batch.session_id,
                    &batch.id,
                    effect_claim,
                )?;
            }
            self.enqueue_pending_refinement(batch)?;
            return Ok(());
        }
        self.service.mark_validation_batch_effects_applied(
            &batch.session_id,
            &batch.id,
            effect_claim,
        )?;
        Ok(())
    }

    fn enqueue_pending_refinement(&self, batch: &CadValidationBatch) -> Result<(), String> {
        let mut active = self
            .active_refinements
            .lock()
            .map_err(|_| "Validation active-refinement lock is poisoned.".to_string())?;
        if !active.insert(batch.id.clone()) {
            return Ok(());
        }
        drop(active);
        if let Err(error) = (self.refinement_enqueue)(&batch.session_id, &batch.run_id) {
            self.active_refinements
                .lock()
                .map_err(|_| "Validation active-refinement lock is poisoned.".to_string())?
                .remove(&batch.id);
            return Err(error);
        }
        Ok(())
    }

    pub fn confirm_refinement_bound(
        &self,
        session_id: &str,
        run_id: &str,
    ) -> Result<usize, String> {
        let run = self
            .service
            .get_agent_run(session_id, run_id)?
            .ok_or_else(|| format!("Agent run not found: {run_id}"))?;
        if run.external_turn_id.is_none() {
            return Err(format!(
                "Agent run has no durable refinement turn binding: {run_id}"
            ));
        }
        let candidates = self
            .service
            .list_validation_batches(session_id)?
            .into_iter()
            .filter(|batch| {
                batch.run_id == run_id
                    && batch.refinement_requested_at.is_some()
                    && batch.refinement_bound_at.is_none()
                    && batch.effects_applied_at.is_none()
            })
            .collect::<Vec<_>>();
        let mut bound = 0;
        for batch in candidates {
            if batch.effects_claimed_at.is_some() {
                let effect_claim = required_effect_claim(&batch)?;
                if self.is_latest(&batch)? {
                    self.service.bind_validation_batch_refinement(
                        session_id,
                        &batch.id,
                        effect_claim,
                    )?;
                } else {
                    self.service.mark_validation_batch_effects_applied(
                        session_id,
                        &batch.id,
                        effect_claim,
                    )?;
                }
            } else {
                self.apply_settled_effects(&batch)?;
            }
            let current = self
                .service
                .get_validation_batch(session_id, &batch.id)?
                .ok_or_else(|| format!("Validation batch not found: {}", batch.id))?;
            if current.refinement_bound_at.is_some() && current.effects_applied_at.is_some() {
                self.active_refinements
                    .lock()
                    .map_err(|_| "Validation active-refinement lock is poisoned.".to_string())?
                    .remove(&batch.id);
                bound += 1;
            }
        }
        Ok(bound)
    }

    fn is_latest(&self, batch: &CadValidationBatch) -> Result<bool, String> {
        let run = self
            .service
            .get_agent_run(&batch.session_id, &batch.run_id)?
            .ok_or_else(|| format!("Agent run not found: {}", batch.run_id))?;
        if run.output_revision_id.as_deref() != Some(batch.revision_id.as_str()) {
            return Ok(false);
        }
        self.service
            .is_latest_validation_batch(&batch.session_id, &batch.id)
    }
}

fn check_terminal(check: &CadValidationCheck) -> bool {
    matches!(
        check.status,
        CadValidationCheckStatus::Succeeded
            | CadValidationCheckStatus::Failed
            | CadValidationCheckStatus::Skipped
    )
}

fn skipped_dfm_report(
    batch: &CadValidationBatch,
    check: &CadValidationCheck,
) -> Result<Option<Value>, String> {
    let skip_reason = check.input_contract.get("skipReason");
    if skip_reason.is_none() {
        return Ok(None);
    }
    if check.kind != CadValidationCheckKind::Dfm
        || skip_reason.and_then(Value::as_str) != Some("not_configured")
        || check.input_contract.get("prepared").is_some()
    {
        return Err("Invalid DFM skip contract; only not_configured without prepared inputs may be skipped.".to_string());
    }
    super::contract::public_validation_check(check, batch)
        .map_err(|error| format!("Invalid frozen DFM skip input: {error}"))?;
    Ok(Some(json!({
        "contractType": "cadgen-ax.dfm_skipped_report.v1",
        "reason": "not_configured",
        "severity": "warning",
        "message": "PrusaSlicer가 설정되지 않아 DFM을 검사하지 않았습니다."
    })))
}
fn required_effect_claim(batch: &CadValidationBatch) -> Result<&str, String> {
    batch
        .effects_claimed_at
        .as_deref()
        .ok_or_else(|| format!("Validation batch effects are not owned: {}", batch.id))
}
fn required_check(
    checks: &[CadValidationCheck],
    kind: CadValidationCheckKind,
) -> Result<&CadValidationCheck, String> {
    checks
        .iter()
        .find(|check| check.kind == kind)
        .ok_or_else(|| format!("Validation batch is missing {kind:?} check."))
}

fn run_blocking_check(
    service: Arc<SessionService>,
    app: &Path,
    batch: &CadValidationBatch,
    check: &CadValidationCheck,
) -> Result<(Value, bool), String> {
    verify_stl_contract(&check.input_contract)?;
    let artifact = batch_artifact(&service, batch)?;
    match check.kind {
        CadValidationCheckKind::Structural => {
            verify_executable_contract(&check.input_contract, "sidecarPath", "sidecarSha256")?;
            let plan: CadModelPlan =
                serde_json::from_value(required(&check.input_contract, "plan")?.clone())
                    .map_err(|e| format!("Structural plan contract is invalid: {e}"))?;
            let path = required_string(&check.input_contract, "sidecarPath")?;
            let result = structural::evaluate_structural_for_revision(
                &service,
                &app.to_path_buf(),
                &batch.session_id,
                Some(&batch.run_id),
                &batch.revision_id,
                &plan,
                Some(&artifact.id),
                Some(path),
            )
            .map_err(|e| e.message)?;
            structural::validate_structural_report(
                &result.report,
                &batch.run_id,
                &batch.revision_id,
            )
            .map_err(|e| e.message)?;
            Ok((result.report, result.passed))
        }
        CadValidationCheckKind::Dfm => {
            let prepared: crate::dfm::PreparedDfmInputs =
                serde_json::from_value(required(&check.input_contract, "prepared")?.clone())
                    .map_err(|e| format!("DFM prepared contract is invalid: {e}"))?;
            let result = crate::dfm::evaluate_prepared(
                &service,
                app,
                &batch.session_id,
                &batch.run_id,
                &batch.revision_id,
                &artifact,
                &prepared,
            )?;
            crate::dfm::validate_report(&result.report, &batch.run_id, &batch.revision_id)?;
            Ok((result.report, result.passed))
        }
        CadValidationCheckKind::Vlm => Err("VLM check cannot run in blocking validator.".into()),
    }
}

fn reject_retired_native_renderer(contract: &Value) -> Result<(), String> {
    if contract.get("rendererSidecarPath").is_some()
        || contract.get("rendererSidecarSha256").is_some()
    {
        return Err(
            "The frozen VLM check uses the retired native renderer contract and cannot be executed; create a new validation run with the MeshPreview renderer."
                .to_string(),
        );
    }
    Ok(())
}

fn verify_preview_renderer_contract(contract: &Value) -> Result<(), String> {
    let renderer = contract
        .get("renderer")
        .and_then(Value::as_object)
        .ok_or_else(|| "VLM check requires a MeshPreview renderer contract.".to_string())?;
    for (field, expected) in [
        ("renderer", super::preview_render::VLM_PREVIEW_RENDERER),
        (
            "rendererEngine",
            super::preview_render::VLM_PREVIEW_RENDERER_ENGINE,
        ),
        (
            "rendererVersion",
            super::preview_render::VLM_PREVIEW_RENDERER_VERSION,
        ),
        ("viewMode", "9-view"),
    ] {
        if renderer.get(field).and_then(Value::as_str) != Some(expected) {
            return Err(format!("VLM MeshPreview renderer {field} is invalid."));
        }
    }
    for (object, field, expected) in [
        ("resolution", "width", 512_u64),
        ("resolution", "height", 512_u64),
        (
            "gridResolution",
            "width",
            u64::from(super::preview_render::VLM_PREVIEW_RENDER_GRID_WIDTH),
        ),
        (
            "gridResolution",
            "height",
            u64::from(super::preview_render::VLM_PREVIEW_RENDER_GRID_HEIGHT),
        ),
    ] {
        if renderer
            .get(object)
            .and_then(Value::as_object)
            .and_then(|value| value.get(field))
            .and_then(Value::as_u64)
            != Some(expected)
        {
            return Err(format!(
                "VLM MeshPreview renderer {object}.{field} is invalid."
            ));
        }
    }
    Ok(())
}

fn vlm_evaluation_snapshot(
    batch: &CadValidationBatch,
    check: &CadValidationCheck,
    image: &CadArtifact,
    app: &Path,
) -> Result<CadValidationCheck, String> {
    let artifact = check
        .input_contract
        .pointer("/stl/artifact")
        .ok_or_else(|| "VLM input missing STL artifact.".to_string())?;
    let final_artifact: CadArtifact =
        serde_json::from_value(artifact.clone()).map_err(|e| e.to_string())?;
    let judge = vlm::build_vlm_contract(image).map_err(|e| e.message)?;
    let request = frozen_vlm_request_for_snapshot(batch, check)?;
    let contract_type = check
        .input_contract
        .get("contractType")
        .and_then(Value::as_str)
        .ok_or_else(|| "VLM check input requires contractType.".to_string())?;
    let contract = match contract_type {
        super::contract::CHECK_INPUT_CONTRACT_TYPE_V1 => {
            super::contract::build_input_contract(super::contract::EvaluationContractInput {
                session_id: &batch.session_id,
                run_id: &batch.run_id,
                revision_id: &batch.revision_id,
                user_request: request
                    .text
                    .as_deref()
                    .expect("validated v1 requests always contain text"),
                final_artifact: &final_artifact,
                rendered_image: image,
                pass_threshold: required(&check.input_contract, "passThreshold")?
                    .as_f64()
                    .ok_or_else(|| "VLM passThreshold invalid.".to_string())?,
                judge_contract: &judge,
                app_data_dir: app,
            })?
        }
        super::contract::CHECK_INPUT_CONTRACT_TYPE_V2 => {
            super::contract::build_input_contract_v2(super::contract::EvaluationContractInputV2 {
                session_id: &batch.session_id,
                run_id: &batch.run_id,
                revision_id: &batch.revision_id,
                request: &request,
                final_artifact: &final_artifact,
                rendered_image: image,
                pass_threshold: required(&check.input_contract, "passThreshold")?
                    .as_f64()
                    .ok_or_else(|| "VLM passThreshold invalid.".to_string())?,
                judge_contract: &judge,
                app_data_dir: app,
            })?
        }
        other => return Err(format!("Unsupported VLM check contractType {other:?}.")),
    };
    let mut object = contract
        .as_object()
        .cloned()
        .ok_or_else(|| "VLM contract is not object.".to_string())?;
    object.insert("evaluationId".into(), Value::String(check.id.clone()));
    object.insert("batchId".into(), Value::String(batch.id.clone()));
    object.insert("attempt".into(), json!(batch.attempt));
    if let Some(plan) = check.input_contract.get("plan") {
        object.insert("plan".into(), plan.clone());
    }
    let mut snapshot = check.clone();
    snapshot.input_contract = Value::Object(object);
    Ok(snapshot)
}

fn frozen_vlm_request(
    service: &SessionService,
    batch: &CadValidationBatch,
    check: &CadValidationCheck,
) -> Result<super::contract::VlmRequest, String> {
    let request = frozen_vlm_request_for_snapshot(batch, check)?;
    if check
        .input_contract
        .get("contractType")
        .and_then(Value::as_str)
        == Some(super::contract::CHECK_INPUT_CONTRACT_TYPE_V2)
    {
        let resolved = service.resolve_agent_run_input_images(&batch.session_id, &batch.run_id)?;
        super::contract::validate_resolved_reference_images(&request, &resolved)?;
    }
    Ok(request)
}

fn frozen_vlm_request_for_snapshot(
    batch: &CadValidationBatch,
    check: &CadValidationCheck,
) -> Result<super::contract::VlmRequest, String> {
    let object = check
        .input_contract
        .as_object()
        .ok_or_else(|| "VLM check input contract must be an object.".to_string())?;
    for (field, expected) in [
        ("sessionId", batch.session_id.as_str()),
        ("runId", batch.run_id.as_str()),
        ("revisionId", batch.revision_id.as_str()),
        ("artifactId", batch.artifact_id.as_str()),
    ] {
        if object.get(field).and_then(Value::as_str) != Some(expected) {
            return Err(format!("VLM check input {field} does not match its batch."));
        }
    }
    match object.get("contractType").and_then(Value::as_str) {
        Some(super::contract::CHECK_INPUT_CONTRACT_TYPE_V1)
        | Some(super::contract::CHECK_INPUT_CONTRACT_TYPE_V2) => {
            super::contract::request_from_contract(&check.input_contract)
        }
        Some(other) => Err(format!("Unsupported VLM check contractType {other:?}.")),
        None => Err("VLM check input requires contractType.".to_string()),
    }
}

fn validate_vlm_check_report(
    batch: &CadValidationBatch,
    check: &CadValidationCheck,
    submission: Value,
) -> Result<super::contract::ValidatedReport, String> {
    let evaluation = CadValidationEvaluation {
        id: check.id.clone(),
        session_id: batch.session_id.clone(),
        run_id: batch.run_id.clone(),
        revision_id: batch.revision_id.clone(),
        artifact_id: batch.artifact_id.clone(),
        kind: CadValidationEvaluationKind::Vlm,
        attempt: batch.attempt,
        status: CadValidationEvaluationStatus::Running,
        evaluator_thread_id: check.evaluator_thread_id.clone(),
        external_turn_id: check.external_turn_id.clone(),
        input_contract: check.input_contract.clone(),
        report: None,
        passed: None,
        score: None,
        pass_threshold: check
            .input_contract
            .get("passThreshold")
            .and_then(Value::as_f64)
            .ok_or_else(|| "VLM check input is missing passThreshold.".to_string())?,
        error: None,
        created_at: check.created_at.clone(),
        started_at: check.started_at.clone(),
        completed_at: None,
    };
    let report = super::contract::build_report_from_submission(&evaluation, submission)?;
    super::contract::validate_report(&evaluation, report)
}

fn build_aggregate(
    batch: &CadValidationBatch,
    checks: &[CadValidationCheck],
) -> Result<Value, String> {
    let mut map = Map::new();
    let mut passed = true;
    let mut issues = Vec::new();
    for kind in [
        CadValidationCheckKind::Structural,
        CadValidationCheckKind::Dfm,
        CadValidationCheckKind::Vlm,
    ] {
        let check = required_check(checks, kind.clone())?;
        let report = check
            .report
            .clone()
            .ok_or_else(|| format!("Terminal {kind:?} check has no report."))?;
        if check.status == CadValidationCheckStatus::Skipped {
            if kind != CadValidationCheckKind::Dfm
                || check.passed.is_some()
                || check.error.is_some()
                || check.started_at.is_some()
            {
                return Err("Only an unstarted DFM check may be aggregated as skipped.".to_string());
            }
            map.insert(
                format!("{:?}", kind).to_lowercase(),
                json!({"status":"skipped","report":report}),
            );
            continue;
        }
        let ok = check
            .passed
            .ok_or_else(|| format!("Succeeded {kind:?} check has no passed."))?;
        passed &= ok;
        if !ok {
            collect_issues(&format!("{:?}", kind).to_lowercase(), &report, &mut issues)?;
        }
        map.insert(
            format!("{:?}", kind).to_lowercase(),
            json!({"passed":ok,"report":report}),
        );
    }
    let failure = if passed {
        Value::Null
    } else {
        json!({"contractType":"cadgen-ax.failure_report.v1","reason":"validation_batch_rejected","summary":"One or more validation checks rejected the final artifact.","nextAction":"outer_loop_refine_source","issues":issues})
    };
    Ok(
        json!({"contractType":"cadgen-ax.finalization_report.v2","batchId":batch.id,"revisionId":batch.revision_id,"artifactId":batch.artifact_id,"attempt":batch.attempt,"passed":passed,"checks":map,"failureReport":failure}),
    )
}
fn ensure_rejection_has_actionable_issue(
    kind: &CadValidationCheckKind,
    report: &Value,
) -> Result<(), String> {
    let mut issues = Vec::new();
    collect_issues(&format!("{kind:?}").to_lowercase(), report, &mut issues).map(|_| ())
}

fn collect_issues(source: &str, report: &Value, out: &mut Vec<Value>) -> Result<usize, String> {
    let initial_len = out.len();
    for key in [
        "issues",
        "findings",
        "diagnostics",
        "checks",
        "inconsistencies",
    ] {
        if let Some(items) = report.get(key).and_then(Value::as_array) {
            for item in items {
                let rejected = item.get("passed").and_then(Value::as_bool) == Some(false)
                    || item
                        .get("severity")
                        .and_then(Value::as_str)
                        .is_some_and(|s| matches!(s, "error" | "major"))
                    || key == "findings"
                    || key == "inconsistencies";
                if rejected {
                    if let Some(obj) = item.as_object() {
                        if let Some(issue) = actionable_issue_from_object(source, obj) {
                            out.push(issue);
                        }
                    } else if let Some(message) =
                        item.as_str().filter(|value| !value.trim().is_empty())
                    {
                        out.push(json!({"source":source,"message":message}));
                    }
                }
            }
        }
    }
    if out.len() == initial_len {
        let failure = report.get("failureReport").and_then(Value::as_object);
        let code = failure
            .and_then(|value| value.get("reason"))
            .and_then(Value::as_str)
            .or_else(|| report.get("code").and_then(Value::as_str));
        let message = failure
            .and_then(|value| value.get("summary"))
            .and_then(Value::as_str)
            .or_else(|| report.get("diagnostic").and_then(Value::as_str));
        match (
            code.filter(|value| !value.trim().is_empty()),
            message.filter(|value| !value.trim().is_empty()),
        ) {
            (Some(code), Some(message)) => {
                out.push(json!({"source":source,"code":code,"message":message}));
            }
            _ => {
                return Err(format!(
                    "Rejected {source} report contains no actionable issue with an actual message and no complete failure reason/summary."
                ));
            }
        }
    }
    Ok(out.len() - initial_len)
}

fn actionable_issue_from_object(source: &str, object: &Map<String, Value>) -> Option<Value> {
    let message = ["message", "summary", "diagnostic", "observed"]
        .into_iter()
        .find_map(|key| object.get(key).and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())?;
    let code = ["code", "name", "reason", "severity"]
        .into_iter()
        .find_map(|key| object.get(key).and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty());
    let mut issue = object.clone();
    issue.insert("source".into(), json!(source));
    issue.insert("message".into(), json!(message));
    if let Some(code) = code {
        issue.insert("code".into(), json!(code));
    }
    Some(Value::Object(issue))
}
fn batch_artifact(
    service: &SessionService,
    batch: &CadValidationBatch,
) -> Result<CadArtifact, String> {
    service
        .get_revision(&batch.session_id, &batch.revision_id)?
        .artifacts
        .into_iter()
        .find(|a| a.id == batch.artifact_id)
        .ok_or_else(|| format!("Validation STL artifact not found: {}", batch.artifact_id))
}
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    v.get(key)
        .ok_or_else(|| format!("Validation input missing {key}."))
}
fn required_string<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    required(v, key)?
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Validation input {key} must be non-empty string."))
}
fn artifact_path(app: &Path, artifact: &CadArtifact) -> Result<PathBuf, String> {
    crate::cli::artifacts::artifact_filesystem_path(app, artifact)
        .map(PathBuf::from)
        .ok_or_else(|| "Rendered artifact path missing.".into())
}
fn verify_stl_contract(c: &Value) -> Result<(), String> {
    let path = PathBuf::from(
        c.pointer("/stl/path")
            .and_then(Value::as_str)
            .ok_or_else(|| "STL contract path missing.".to_string())?,
    );
    let expected = c
        .pointer("/stl/sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| "STL contract sha256 missing.".to_string())?;
    let bytes = std::fs::read(&path)
        .map_err(|e| format!("Immutable STL unavailable {}: {e}", path.display()))?;
    let actual = crate::storage::sha256_hex(&bytes);
    if actual != expected {
        return Err(format!(
            "Immutable STL hash changed: expected {expected}, received {actual}."
        ));
    }
    Ok(())
}
fn verify_executable_contract(c: &Value, path_key: &str, hash_key: &str) -> Result<(), String> {
    let path = required_string(c, path_key)?;
    let expected = required_string(c, hash_key)?;
    let actual = crate::storage::sha256_hex(
        &std::fs::read(path)
            .map_err(|e| format!("Validator executable unavailable {path}: {e}"))?,
    );
    if actual != expected {
        return Err(format!(
            "Validator executable changed after queueing: {path}."
        ));
    }
    Ok(())
}

fn redact_validation_error_paths(error: &str, cwd: &Path, app_data_dir: &Path) -> String {
    let mut roots = Vec::new();
    for (root, replacement) in [
        (app_data_dir, "[managed-app-data]"),
        (cwd, "[validation-working-directory]"),
    ] {
        if root.components().count() > 1 {
            roots.push((root.to_string_lossy().into_owned(), replacement));
        }
        if let Ok(canonical) = std::fs::canonicalize(root) {
            if canonical.components().count() > 1 {
                roots.push((canonical.to_string_lossy().into_owned(), replacement));
            }
        }
    }
    roots.sort_by(|left, right| right.0.len().cmp(&left.0.len()));
    roots.dedup_by(|left, right| left.0 == right.0);
    roots
        .into_iter()
        .fold(error.to_string(), |redacted, (root, replacement)| {
            redacted.replace(&root, replacement)
        })
}

#[cfg(test)]
mod tests {
    // test-meta: level=integration; requires=filesystem; purpose=contract
    use super::*;
    use crate::session_repository::SqliteSessionRepository;
    use crate::storage::{self, StorageLayout};
    use base64::Engine;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct NeverVlm;
    #[async_trait]
    impl VlmCheckExecutor for NeverVlm {
        async fn evaluate(&self, _: CodexVlmCheckInput) -> Result<Value, String> {
            Err("unexpected VLM execution".into())
        }
        async fn recover(&self, _: &CadValidationCheck) -> Result<Value, String> {
            Err("unexpected VLM recovery".into())
        }
    }

    struct RecoveringVlm {
        recover_count: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl VlmCheckExecutor for RecoveringVlm {
        async fn evaluate(&self, _: CodexVlmCheckInput) -> Result<Value, String> {
            Err("queued VLM evaluation was not expected".into())
        }
        async fn recover(&self, _: &CadValidationCheck) -> Result<Value, String> {
            self.recover_count.fetch_add(1, Ordering::SeqCst);
            Err("simulated recovered VLM operational failure".into())
        }
    }

    struct CapturingVlm {
        rendered_path: Arc<Mutex<Option<PathBuf>>>,
        input_contract: Arc<Mutex<Option<Value>>>,
    }
    #[async_trait]
    impl VlmCheckExecutor for CapturingVlm {
        async fn evaluate(&self, input: CodexVlmCheckInput) -> Result<Value, String> {
            *self.rendered_path.lock().unwrap() = Some(input.rendered_image_path);
            *self.input_contract.lock().unwrap() = Some(input.check.input_contract);
            Err("captured cached browser render".into())
        }
        async fn recover(&self, _: &CadValidationCheck) -> Result<Value, String> {
            Err("unexpected recovery".into())
        }
    }

    struct OverlapProbe {
        barrier: tokio::sync::Barrier,
        active: AtomicUsize,
        peak: AtomicUsize,
    }
    #[async_trait]
    impl CheckExecutionProbe for OverlapProbe {
        async fn entered(&self, _: CadValidationCheckKind) {
            let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            self.barrier.wait().await;
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct Fixture {
        service: Arc<SessionService>,
        session: String,
        run: String,
        revision: String,
        artifact: String,
        artifact_path: String,
        artifact_sha256: String,
        cwd: PathBuf,
    }
    fn fixture() -> Fixture {
        let cwd = std::env::temp_dir().join(format!("batch-coordinator-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&cwd).unwrap();
        let service = Arc::new(SessionService::new(cwd.clone()));
        populate_fixture(service, cwd)
    }
    fn persistent_fixture() -> (Fixture, StorageLayout) {
        let app_data_dir =
            std::env::temp_dir().join(format!("batch-coordinator-db-{}", uuid::Uuid::new_v4()));
        let layout = StorageLayout::from_app_data_dir(app_data_dir.clone());
        storage::initialize_storage(&layout).unwrap();
        let service = Arc::new(
            SessionService::with_repository(
                layout.clone(),
                Arc::new(SqliteSessionRepository::new(layout.clone())),
            )
            .unwrap(),
        );
        (populate_fixture(service, app_data_dir), layout)
    }
    fn populate_fixture(service: Arc<SessionService>, cwd: PathBuf) -> Fixture {
        let session = service
            .create_session(CreateCadSessionInput::default())
            .unwrap();
        let (run, _) = service
            .create_agent_run(
                &session.session_id,
                "make bracket".into(),
                None,
                Some("test".into()),
                None,
            )
            .unwrap();
        let revision = service
            .update_model_source(UpdateModelSourceInput {
                session_id: session.session_id.clone(),
                source_language: CadSourceLanguage::Cadquery,
                source: "import cadquery as cq\nresult = cq.Workplane(\"XY\").box(1, 1, 1)".into(),
                parent_revision_id: None,
                parameters: None,
            })
            .unwrap()
            .revision_id;
        service
            .link_agent_run_output_revision(&session.session_id, &run.id, revision.clone())
            .unwrap();
        let artifact = service
            .seed_test_artifact_bytes(
                &revision,
                CadArtifactKind::Stl,
                "stl",
                b"solid x\nendsolid x\n",
                None,
            )
            .unwrap();
        let artifact_path = artifact.metadata.as_ref().unwrap()["path"]
            .as_str()
            .unwrap()
            .to_string();
        let artifact_sha256 = artifact.metadata.as_ref().unwrap()["sha256"]
            .as_str()
            .unwrap()
            .to_string();
        Fixture {
            service,
            session: session.session_id,
            run: run.id,
            revision,
            artifact: artifact.id,
            artifact_path,
            artifact_sha256,
            cwd,
        }
    }
    fn create_batch(f: &Fixture) -> (CadValidationBatch, Vec<CadValidationCheck>) {
        create_batch_with_optional_dfm(f, false)
    }

    fn create_batch_with_optional_dfm(
        f: &Fixture,
        skip_dfm: bool,
    ) -> (CadValidationBatch, Vec<CadValidationCheck>) {
        let managed_path = f.cwd.join("validation-fixture");
        let hash = "a".repeat(64);
        f.service
            .create_validation_batch(CadValidationBatchCreate {
                session_id: f.session.clone(),
                run_id: f.run.clone(),
                revision_id: f.revision.clone(),
                artifact_id: f.artifact.clone(),
                checks: vec![
                    CadValidationCheckCreate {
                        kind: CadValidationCheckKind::Structural,
                        input_contract: json!({
                            "contractType":"cadgen-ax.structural_check_input.v1",
                            "sessionId":f.session,
                            "runId":f.run,
                            "revisionId":f.revision,
                            "artifactId":f.artifact,
                            "stl":{"path":f.artifact_path,"sha256":f.artifact_sha256},
                            "sidecarPath":managed_path.join("structural"),
                            "sidecarSha256":hash
                        }),
                    },
                    CadValidationCheckCreate {
                        kind: CadValidationCheckKind::Dfm,
                        input_contract: if skip_dfm { json!({
                            "contractType":"cadgen-ax.dfm_check_input.v1",
                            "sessionId":f.session,
                            "runId":f.run,
                            "revisionId":f.revision,
                            "artifactId":f.artifact,
                            "stl":{"path":f.artifact_path,"sha256":f.artifact_sha256},
                            "skipReason":"not_configured"
                        }) } else { json!({
                            "contractType":"cadgen-ax.dfm_check_input.v1",
                            "sessionId":f.session,
                            "runId":f.run,
                            "revisionId":f.revision,
                            "artifactId":f.artifact,
                            "stl":{"path":f.artifact_path,"sha256":f.artifact_sha256},
                            "prepared":{
                                "executable":{"path":managed_path.join("prusaslicer"),"version":"PrusaSlicer fixture"},
                                "executableSha256":hash,
                                "profile":{"hash":hash,"keySettings":{
                                    "printer_technology":"FFF",
                                    "nozzle_diameter":"0.4",
                                    "filament_diameter":"1.75",
                                    "layer_height":"0.2",
                                    "gcode_flavor":"reprap"
                                }}
                            }
                        }) },
                    },
                    CadValidationCheckCreate {
                        kind: CadValidationCheckKind::Vlm,
                        input_contract: json!({
                            "contractType":"cadgen-ax.vlm_check_input.v2",
                            "sessionId":f.session,
                            "runId":f.run,
                            "revisionId":f.revision,
                            "artifactId":f.artifact,
                            "kind":"vlm",
                            "request":{"text":"make bracket", "referenceImages":[]},
                            "passThreshold":crate::validation_plane::contract::VLM_PASS_THRESHOLD,
                            "stl":{"path":f.artifact_path,"sha256":f.artifact_sha256},
                            "rendererSidecarPath":managed_path.join("renderer"),
                            "rendererSidecarSha256":hash
                        }),
                    },
                ],
            })
            .unwrap()
    }

    fn successful_check_report(f: &Fixture, check: &CadValidationCheck) -> Value {
        match check.kind {
            CadValidationCheckKind::Structural => json!({
                "contractType":"cadgen-ax.structural_report.v1",
                "runId":f.run,
                "revisionId":f.revision,
                "artifactId":f.artifact,
                "passed":true,
                "checks":[{"name":"body_interference","passed":true,"severity":"info","message":"ok","thresholdMm3":1.0,"candidatePairs":0,"interferences":[]}]
            }),
            CadValidationCheckKind::Dfm => json!({
                "contractType":"cadgen-ax.dfm_report.v1",
                "runId":f.run,
                "revisionId":f.revision,
                "artifactId":f.artifact,
                "passed":true,
                "checks":[{"name":"gcode_generated","passed":true,"severity":"info","message":"generated"}],
                "diagnostics":[],
                "profileHash":"a".repeat(64),
                "keySettings":{
                    "printer_technology":"FFF",
                    "nozzle_diameter":"0.4",
                    "filament_diameter":"1.75",
                    "layer_height":"0.2",
                    "gcode_flavor":"reprap"
                },
                "gcodeArtifactId":"gcode-fixture"
            }),
            CadValidationCheckKind::Vlm => json!({
                "contractType":"cadgen-ax.vlm_judge_report.v1",
                "evaluationId":check.id,
                "sessionId":f.session,
                "runId":f.run,
                "revisionId":f.revision,
                "artifactId":f.artifact,
                "kind":"vlm",
                "attempt":1,
                "scores":{"structure":3,"components":3,"proportions":3},
                "composite":9,
                "score":1.0,
                "passed":true,
                "failureReport":null
            }),
        }
    }

    fn rejecting_check_report(f: &Fixture, check: &CadValidationCheck) -> Value {
        match check.kind {
            CadValidationCheckKind::Structural => json!({
                "contractType":"cadgen-ax.structural_report.v1",
                "runId":f.run,
                "revisionId":f.revision,
                "artifactId":f.artifact,
                "passed":false,
                "checks":[{"name":"body_interference","passed":false,"severity":"error","message":"overlap"}],
                "failureReport":{"contractType":"cadgen-ax.failure_report.v1","reason":"body_interference_failed","nextAction":"refine_plan_or_source"}
            }),
            CadValidationCheckKind::Dfm => json!({
                "contractType":"cadgen-ax.dfm_report.v1",
                "runId":f.run,
                "revisionId":f.revision,
                "artifactId":f.artifact,
                "passed":false,
                "checks":[{"name":"slicer_diagnostics","passed":false,"severity":"error","message":"bridge"}],
                "diagnostics":[{"severity":"error","stream":"stderr","message":"bridge"}],
                "profileHash":"a".repeat(64),
                "keySettings":{
                    "printer_technology":"FFF",
                    "nozzle_diameter":"0.4",
                    "filament_diameter":"1.75",
                    "layer_height":"0.2",
                    "gcode_flavor":"reprap"
                }
            }),
            CadValidationCheckKind::Vlm => successful_check_report(f, check),
        }
    }
    fn start_all(f: &Fixture, checks: &[CadValidationCheck]) {
        for check in checks {
            match check.kind {
                CadValidationCheckKind::Structural | CadValidationCheckKind::Dfm => {
                    f.service
                        .start_validation_check(&f.session, &check.id)
                        .unwrap();
                }
                CadValidationCheckKind::Vlm => {
                    let now = timestamp();
                    let thread = CadAgentThread {
                        id: format!("thread-{}", check.id),
                        session_id: f.session.clone(),
                        plane: CadAgentPlane::Validation,
                        owner_id: check.id.clone(),
                        external_agent: "fake".into(),
                        external_thread_id: format!("external-{}", check.id),
                        status: CadAgentThreadStatus::Active,
                        connection_generation: Some(1),
                        created_at: now.clone(),
                        updated_at: now,
                        last_resumed_at: None,
                        archived_at: None,
                        replaced_by_id: None,
                        metadata: None,
                    };
                    f.service.upsert_agent_thread(thread.clone()).unwrap();
                    f.service
                        .bind_validation_check(&f.session, &check.id, &thread.id, "turn-1")
                        .unwrap();
                }
            }
        }
    }
    fn complete_rejecting_checks(f: &Fixture, checks: &[CadValidationCheck]) {
        start_all(f, checks);
        for check in checks {
            let passed = check.kind == CadValidationCheckKind::Vlm;
            let report = rejecting_check_report(f, check);
            f.service
                .complete_validation_check(&f.session, &check.id, report, passed)
                .unwrap();
        }
    }
    fn coordinator(f: &Fixture, count: Arc<AtomicUsize>) -> ValidationCoordinator {
        ValidationCoordinator::new(
            f.service.clone(),
            Arc::new(NeverVlm),
            Arc::new(move |_, _| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
            f.cwd.clone(),
        )
        .unwrap()
    }

    fn batch() -> CadValidationBatch {
        CadValidationBatch {
            id: "batch-1".into(),
            session_id: "session-1".into(),
            run_id: "run-1".into(),
            revision_id: "revision-1".into(),
            artifact_id: "artifact-1".into(),
            attempt: 1,
            status: CadValidationBatchStatus::Running,
            aggregate_report: None,
            created_at: "1".into(),
            started_at: Some("1".into()),
            settlement_claimed_at: None,
            settled_at: None,
            effects_claimed_at: None,
            refinement_requested_at: None,
            refinement_bound_at: None,
            effects_applied_at: None,
        }
    }
    fn check(kind: CadValidationCheckKind, passed: bool, report: Value) -> CadValidationCheck {
        CadValidationCheck {
            id: format!("{kind:?}"),
            batch_id: "batch-1".into(),
            session_id: "session-1".into(),
            kind,
            status: CadValidationCheckStatus::Succeeded,
            input_contract: json!({}),
            report: Some(report),
            passed: Some(passed),
            error: None,
            evaluator_thread_id: None,
            external_turn_id: None,
            created_at: "1".into(),
            started_at: Some("1".into()),
            completed_at: Some("2".into()),
        }
    }

    // test-meta: level=unit; requires=none; purpose=contract
    #[test]
    fn multiple_rejections_are_aggregated_with_source_tags() {
        let checks = vec![
            check(
                CadValidationCheckKind::Structural,
                false,
                json!({"checks":[{"passed":false,"code":"wall","message":"thin"}]}),
            ),
            check(
                CadValidationCheckKind::Dfm,
                false,
                json!({"diagnostics":[{"severity":"error","code":"bridge","message":"unsupported"}]}),
            ),
            check(CadValidationCheckKind::Vlm, true, json!({"findings":[]})),
        ];
        let aggregate = build_aggregate(&batch(), &checks).unwrap();
        assert_eq!(aggregate["passed"], false);
        let issues = aggregate["failureReport"]["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0]["source"], "structural");
        assert_eq!(issues[1]["source"], "dfm");
        assert_eq!(
            aggregate["failureReport"]["reason"],
            "validation_batch_rejected"
        );
    }

    // test-meta: level=integration; requires=filesystem,sqlite; purpose=contract
    #[tokio::test]
    async fn unconfigured_dfm_warns_without_rejection_and_survives_restart() {
        let (f, layout) = persistent_fixture();
        let (batch, checks) = create_batch_with_optional_dfm(&f, true);
        let dfm = required_check(&checks, CadValidationCheckKind::Dfm).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let c = coordinator(&f, count.clone());
        c.execute_blocking_check(batch.clone(), dfm.clone())
            .await
            .unwrap();
        let skipped = f
            .service
            .get_validation_check(&f.session, &dfm.id)
            .unwrap()
            .unwrap();
        assert_eq!(serde_json::to_value(&skipped.status).unwrap(), "skipped");
        assert!(skipped.passed.is_none());
        assert!(skipped.error.is_none());
        assert!(skipped.started_at.is_none());
        assert!(skipped.completed_at.is_some());
        assert_eq!(skipped.report.as_ref().unwrap()["reason"], "not_configured");
        assert_eq!(skipped.report.as_ref().unwrap()["severity"], "warning");
        assert!(skipped.report.as_ref().unwrap().get("passed").is_none());
        assert!(f
            .service
            .start_validation_check(&f.session, &dfm.id)
            .is_err());
        assert!(f
            .service
            .fail_validation_check(&f.session, &dfm.id, "late error".into())
            .is_err());

        let executed = checks
            .iter()
            .filter(|check| check.kind != CadValidationCheckKind::Dfm)
            .cloned()
            .collect::<Vec<_>>();
        start_all(&f, &executed);
        for check in &executed {
            f.service
                .complete_validation_check(
                    &f.session,
                    &check.id,
                    successful_check_report(&f, check),
                    true,
                )
                .unwrap();
        }
        c.try_settle_batch(&f.session, &batch.id).unwrap();
        let state = f.service.get_session_state(&f.session).unwrap();
        let aggregate = state.validation_batches[0]
            .aggregate_report
            .as_ref()
            .unwrap();
        assert_eq!(aggregate["passed"], true);
        assert_eq!(aggregate["checks"]["dfm"]["status"], "skipped");
        assert!(aggregate["checks"]["dfm"].get("passed").is_none());
        assert_eq!(state.agent_runs[0].status, CadAgentRunStatus::Completed);
        assert_eq!(count.load(Ordering::SeqCst), 0);

        let reloaded = Arc::new(
            SessionService::with_repository(
                layout.clone(),
                Arc::new(SqliteSessionRepository::new(layout)),
            )
            .unwrap(),
        );
        let recovered = reloaded
            .get_validation_check(&f.session, &dfm.id)
            .unwrap()
            .unwrap();
        assert_eq!(recovered, skipped);
        let recovered_coordinator = ValidationCoordinator::new(
            reloaded.clone(),
            Arc::new(NeverVlm),
            Arc::new(|_, _| Err("unexpected refinement".into())),
            f.cwd.clone(),
        )
        .unwrap();
        recovered_coordinator.recover_startup().unwrap();
        assert_eq!(
            reloaded
                .get_validation_check(&f.session, &dfm.id)
                .unwrap()
                .unwrap(),
            skipped
        );
    }

    // test-meta: level=unit; requires=none; purpose=contract
    #[test]
    fn skipped_dfm_does_not_hide_structural_rejection() {
        let mut skipped = check(
            CadValidationCheckKind::Dfm,
            true,
            json!({
                "contractType":"cadgen-ax.dfm_skipped_report.v1",
                "reason":"not_configured", "severity":"warning", "message":"DFM was not evaluated."
            }),
        );
        skipped.status = serde_json::from_value(json!("skipped")).unwrap();
        skipped.passed = None;
        skipped.started_at = None;
        let checks = vec![
            check(
                CadValidationCheckKind::Structural,
                false,
                json!({"checks":[{"passed":false,"message":"wall too thin"}]}),
            ),
            skipped,
            check(CadValidationCheckKind::Vlm, true, json!({})),
        ];
        let aggregate = build_aggregate(&batch(), &checks).unwrap();
        assert_eq!(aggregate["passed"], false);
        assert_eq!(
            aggregate["failureReport"]["issues"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            aggregate["failureReport"]["issues"][0]["source"],
            "structural"
        );
    }

    // test-meta: level=unit; requires=none; purpose=contract,regression
    /// ADR-0005 (#145): the agent receives where bodies interfere, not only
    /// that the Structural check failed (session c1b87436 lost the details).
    #[test]
    fn structural_interference_details_reach_the_failure_report() {
        let found = json!({
            "left": {"bodyNumber": 1, "label": "base.deck"},
            "right": {"bodyNumber": 2, "label": "pump.motor"},
            "overlapVolumeMm3": 200.0,
            "centroid": [9.0, 5.0, 5.0],
            "bounds": {"min": [8.0, 0.0, 0.0], "max": [10.0, 10.0, 10.0]}
        });
        let checks = vec![
            check(
                CadValidationCheckKind::Structural,
                false,
                json!({"passed": false, "checks": [
                    {"name": "solid_validity", "passed": true, "severity": "info",
                     "message": "2 exact solids.", "bodyCount": 2},
                    {"name": "body_interference", "passed": false, "severity": "error",
                     "message": "base.deck and pump.motor overlap by 200 mm^3.",
                     "thresholdMm3": 1.0, "interferences": [found.clone()]}
                ], "failureReport": {"contractType": "cadgen-ax.failure_report.v1",
                    "reason": "body_interference_failed"}}),
            ),
            check(CadValidationCheckKind::Dfm, true, json!({})),
            check(CadValidationCheckKind::Vlm, true, json!({})),
        ];
        let aggregate = build_aggregate(&batch(), &checks).unwrap();
        let issues = aggregate["failureReport"]["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0]["source"], "structural");
        assert_eq!(issues[0]["code"], "body_interference");
        assert_eq!(issues[0]["interferences"], json!([found]));
    }

    // test-meta: level=unit; requires=none; purpose=contract
    #[test]
    fn operational_failure_cannot_be_aggregated_as_rejection() {
        let checks = vec![
            check(CadValidationCheckKind::Structural, true, json!({})),
            CadValidationCheck {
                id: "dfm".into(),
                batch_id: "batch-1".into(),
                session_id: "session-1".into(),
                kind: CadValidationCheckKind::Dfm,
                status: CadValidationCheckStatus::Failed,
                input_contract: json!({}),
                report: None,
                passed: None,
                error: Some("slicer unavailable".into()),
                evaluator_thread_id: None,
                external_turn_id: None,
                created_at: "1".into(),
                started_at: Some("1".into()),
                completed_at: Some("2".into()),
            },
            check(CadValidationCheckKind::Vlm, true, json!({})),
        ];
        assert!(build_aggregate(&batch(), &checks).is_err());
        assert!(checks[1].report.is_none());
        assert!(checks[1].passed.is_none());
    }

    #[test]
    fn rejection_without_actual_actionable_issue_is_an_operational_contract_failure() {
        let checks = vec![
            check(
                CadValidationCheckKind::Structural,
                false,
                json!({"passed":false,"checks":[]}),
            ),
            check(CadValidationCheckKind::Dfm, true, json!({})),
            check(CadValidationCheckKind::Vlm, true, json!({})),
        ];
        let error = build_aggregate(&batch(), &checks).unwrap_err();
        assert!(error.contains("no actionable issue"));

        let f = fixture();
        let (_, persisted) = create_batch(&f);
        let structural = required_check(&persisted, CadValidationCheckKind::Structural).unwrap();
        f.service
            .start_validation_check(&f.session, &structural.id)
            .unwrap();
        coordinator(&f, Arc::new(AtomicUsize::new(0)))
            .persist_check_result(structural, Ok((json!({"passed":false,"checks":[]}), false)))
            .unwrap();
        let failed = f
            .service
            .get_validation_check(&f.session, &structural.id)
            .unwrap()
            .unwrap();
        assert_eq!(failed.status, CadValidationCheckStatus::Failed);
        assert!(failed.report.is_none());
        assert!(failed.error.unwrap().contains("not actionable"));
    }

    #[test]
    fn receiving_system_adds_vlm_passed_before_database_persistence() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        start_all(&f, &checks);
        let check = f
            .service
            .get_validation_check(
                &f.session,
                &required_check(&checks, CadValidationCheckKind::Vlm)
                    .unwrap()
                    .id,
            )
            .unwrap()
            .unwrap();
        let submission = json!({
            "contractType": crate::validation_plane::contract::SUBMISSION_CONTRACT_TYPE,
            "scores": {"structure": 3, "components": 2, "proportions": 2},
            "inconsistencies": ["A minor view-to-view mismatch remains."]
        });
        let validated = validate_vlm_check_report(&batch, &check, submission).unwrap();
        assert!(validated.passed);
        assert_eq!(validated.report["passed"], true);
        f.service
            .complete_validation_check(
                &check.session_id,
                &check.id,
                validated.report,
                validated.passed,
            )
            .unwrap();

        let persisted = f
            .service
            .get_validation_check(&check.session_id, &check.id)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.passed, Some(true));
        assert_eq!(persisted.report.as_ref().unwrap()["passed"], true);
        assert_eq!(persisted.report.as_ref().unwrap()["composite"], 7);
        assert_eq!(
            persisted.report.as_ref().unwrap()["inconsistencies"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn execute_batch_enters_all_three_check_paths_concurrently() {
        let f = fixture();
        let (batch, _) = create_batch(&f);
        let probe = Arc::new(OverlapProbe {
            barrier: tokio::sync::Barrier::new(3),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        });
        let coordinator =
            coordinator(&f, Arc::new(AtomicUsize::new(0))).with_execution_probe(probe.clone());
        coordinator.execute_batch(batch.clone()).await.unwrap();
        assert_eq!(probe.peak.load(Ordering::SeqCst), 3);
        let settled = f
            .service
            .get_validation_batch(&f.session, &batch.id)
            .unwrap()
            .unwrap();
        assert_eq!(settled.status, CadValidationBatchStatus::Failed);
        assert!(settled.settled_at.is_some());
    }

    #[tokio::test]
    async fn startup_reexecutes_running_blocking_checks_and_recovers_running_vlm() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        start_all(&f, &checks);
        let recover_count = Arc::new(AtomicUsize::new(0));
        let coordinator = ValidationCoordinator::new(
            f.service.clone(),
            Arc::new(RecoveringVlm {
                recover_count: recover_count.clone(),
            }),
            Arc::new(|_, _| Ok(())),
            f.cwd.clone(),
        )
        .unwrap();
        coordinator.recover_startup().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if f.service
                    .get_validation_batch(&f.session, &batch.id)
                    .unwrap()
                    .unwrap()
                    .settled_at
                    .is_some()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(recover_count.load(Ordering::SeqCst), 1);
        let recovered = f
            .service
            .list_validation_checks(&f.session, &batch.id)
            .unwrap();
        for kind in [
            CadValidationCheckKind::Structural,
            CadValidationCheckKind::Dfm,
        ] {
            let check = required_check(&recovered, kind).unwrap();
            assert_eq!(check.status, CadValidationCheckStatus::Failed);
            assert!(!check.error.as_deref().unwrap().is_empty());
        }
        assert_eq!(
            required_check(&recovered, CadValidationCheckKind::Vlm)
                .unwrap()
                .status,
            CadValidationCheckStatus::Failed
        );
    }

    #[test]
    fn structural_and_print_volume_rejections_reach_one_refinement_request() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        start_all(&f, &checks);
        for check in &checks {
            let passed = check.kind == CadValidationCheckKind::Vlm;
            let mut report = rejecting_check_report(&f, check);
            if check.kind == CadValidationCheckKind::Dfm {
                report["checks"] = json!([{
                    "name":"gcode_generated", "passed":false, "severity":"error",
                    "message":"All objects are outside of the print volume."
                }]);
                report["diagnostics"] = json!([{
                    "severity":"error", "stream":"stderr",
                    "message":"All objects are outside of the print volume."
                }]);
                crate::dfm::validate_report(&report, &f.run, &f.revision).unwrap();
            }
            f.service
                .complete_validation_check(&f.session, &check.id, report, passed)
                .unwrap();
        }
        let count = Arc::new(AtomicUsize::new(0));
        let coordinator = coordinator(&f, count.clone());
        coordinator.try_settle_batch(&f.session, &batch.id).unwrap();
        coordinator.try_settle_batch(&f.session, &batch.id).unwrap();
        let state = f.service.get_session_state(&f.session).unwrap();
        let run = state.agent_runs.iter().find(|run| run.id == f.run).unwrap();
        assert_eq!(run.status, CadAgentRunStatus::Running);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let settled = f
            .service
            .get_validation_batch(&f.session, &batch.id)
            .unwrap()
            .unwrap();
        assert!(settled.refinement_requested_at.is_some());
        let workflow = f.service.get_internal_workflow_state(&f.session).unwrap();
        let failure = workflow.outer_iterations[0]
            .failure_report
            .as_ref()
            .unwrap();
        let issues = failure["issues"].as_array().unwrap();
        assert!(issues.iter().any(|issue| issue["source"] == "structural"));
        assert!(issues.iter().any(|issue| {
            issue["source"] == "dfm"
                && issue["message"] == "All objects are outside of the print volume."
        }));
    }

    #[test]
    fn rejecting_batch_persists_one_outer_iteration_and_enqueues_once() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        complete_rejecting_checks(&f, &checks);
        let count = Arc::new(AtomicUsize::new(0));
        let coordinator = coordinator(&f, count.clone());
        coordinator.try_settle_batch(&f.session, &batch.id).unwrap();
        coordinator.try_settle_batch(&f.session, &batch.id).unwrap();
        let state = f.service.get_session_state(&f.session).unwrap();
        assert_eq!(state.workflow.outer_iterations.len(), 1);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(
            state.workflow.outer_iterations[0]
                .failure_report
                .as_ref()
                .unwrap()["reason"],
            "validation_batch_rejected"
        );
    }

    // test-meta: level=integration; requires=filesystem,sqlite; purpose=contract,regression
    #[test]
    fn requested_refinement_is_reenqueued_after_restart_before_turn_binding() {
        let (f, layout) = persistent_fixture();
        let (batch, checks) = create_batch(&f);
        complete_rejecting_checks(&f, &checks);
        let initial_count = Arc::new(AtomicUsize::new(0));
        coordinator(&f, initial_count.clone())
            .try_settle_batch(&f.session, &batch.id)
            .unwrap();
        assert_eq!(initial_count.load(Ordering::SeqCst), 1);
        let requested = f
            .service
            .get_validation_batch(&f.session, &batch.id)
            .unwrap()
            .unwrap();
        assert!(requested.refinement_requested_at.is_some());
        assert!(requested.refinement_bound_at.is_none());
        assert!(requested.effects_applied_at.is_none());

        let session_id = f.session.clone();
        let run_id = f.run.clone();
        let batch_id = batch.id.clone();
        let cwd = f.cwd.clone();
        drop(f);
        let restarted_service = Arc::new(
            SessionService::with_repository(
                layout.clone(),
                Arc::new(SqliteSessionRepository::new(layout)),
            )
            .unwrap(),
        );
        let restart_count = Arc::new(AtomicUsize::new(0));
        let restarted = ValidationCoordinator::new(
            restarted_service.clone(),
            Arc::new(NeverVlm),
            {
                let restart_count = restart_count.clone();
                Arc::new(move |_, _| {
                    restart_count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            },
            cwd,
        )
        .unwrap();
        restarted.recover_startup().unwrap();
        assert_eq!(restart_count.load(Ordering::SeqCst), 1);
        let recovered = restarted_service
            .get_validation_batch(&session_id, &batch_id)
            .unwrap()
            .unwrap();
        assert!(recovered.refinement_requested_at.is_some());
        assert!(recovered.refinement_bound_at.is_none());
        assert!(recovered.effects_applied_at.is_none());
        assert_eq!(
            restarted_service
                .get_agent_run(&session_id, &run_id)
                .unwrap()
                .unwrap()
                .active_step
                .as_deref(),
            Some("Refining after validation batch")
        );
    }

    // test-meta: level=integration; requires=filesystem,sqlite; purpose=contract,regression
    #[test]
    fn persisted_turn_binding_is_confirmed_after_restart_without_duplicate_enqueue() {
        let (f, layout) = persistent_fixture();
        let (batch, checks) = create_batch(&f);
        complete_rejecting_checks(&f, &checks);
        let initial_count = Arc::new(AtomicUsize::new(0));
        coordinator(&f, initial_count.clone())
            .try_settle_batch(&f.session, &batch.id)
            .unwrap();
        f.service
            .update_agent_run_external_metadata(
                &f.session,
                &f.run,
                Some("codex".into()),
                Some("thread-refine".into()),
                Some("turn-refine".into()),
            )
            .unwrap();

        let session_id = f.session.clone();
        let run_id = f.run.clone();
        let batch_id = batch.id.clone();
        let cwd = f.cwd.clone();
        drop(f);
        let restarted_service = Arc::new(
            SessionService::with_repository(
                layout.clone(),
                Arc::new(SqliteSessionRepository::new(layout)),
            )
            .unwrap(),
        );
        let candidates = restarted_service
            .list_startup_agent_run_recovery_candidates()
            .unwrap();
        assert!(candidates.iter().any(|candidate| {
            candidate.run_id == run_id
                && candidate.action == CadAgentRunRecoveryAction::QueryHistory
        }));
        let restart_count = Arc::new(AtomicUsize::new(0));
        let restarted = ValidationCoordinator::new(
            restarted_service.clone(),
            Arc::new(NeverVlm),
            {
                let restart_count = restart_count.clone();
                Arc::new(move |_, _| {
                    restart_count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            },
            cwd,
        )
        .unwrap();
        restarted.recover_startup().unwrap();
        assert_eq!(restart_count.load(Ordering::SeqCst), 0);
        let recovered = restarted_service
            .get_validation_batch(&session_id, &batch_id)
            .unwrap()
            .unwrap();
        assert!(recovered.refinement_requested_at.is_some());
        assert!(recovered.refinement_bound_at.is_some());
        assert!(recovered.effects_applied_at.is_some());
    }

    #[test]
    fn operational_failure_fails_run_without_iteration_or_refinement() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        start_all(&f, &checks);
        for check in &checks {
            if check.kind == CadValidationCheckKind::Dfm {
                f.service
                    .fail_validation_check(&f.session, &check.id, "slicer crashed".into())
                    .unwrap();
            } else {
                f.service
                    .complete_validation_check(
                        &f.session,
                        &check.id,
                        successful_check_report(&f, check),
                        true,
                    )
                    .unwrap();
            }
        }
        let count = Arc::new(AtomicUsize::new(0));
        coordinator(&f, count.clone())
            .try_settle_batch(&f.session, &batch.id)
            .unwrap();
        let state = f.service.get_session_state(&f.session).unwrap();
        assert!(state.workflow.outer_iterations.is_empty());
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert_eq!(
            state
                .agent_runs
                .iter()
                .find(|run| run.id == f.run)
                .unwrap()
                .status,
            CadAgentRunStatus::Failed
        );
        assert!(f
            .service
            .get_validation_batch(&f.session, &batch.id)
            .unwrap()
            .unwrap()
            .aggregate_report
            .is_none());
    }

    #[test]
    fn operational_failure_redacts_managed_paths_from_run_and_event() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        start_all(&f, &checks);
        let private_path = f
            .service
            .app_data_dir()
            .join("validation/private-codex-error.log");
        for check in &checks {
            if check.kind == CadValidationCheckKind::Vlm {
                f.service
                    .fail_validation_check(
                        &f.session,
                        &check.id,
                        format!("Codex failed while reading {}", private_path.display()),
                    )
                    .unwrap();
            } else {
                f.service
                    .complete_validation_check(
                        &f.session,
                        &check.id,
                        successful_check_report(&f, check),
                        true,
                    )
                    .unwrap();
            }
        }

        coordinator(&f, Arc::new(AtomicUsize::new(0)))
            .try_settle_batch(&f.session, &batch.id)
            .unwrap();
        let state = f.service.get_session_state(&f.session).unwrap();
        let run = state.agent_runs.iter().find(|run| run.id == f.run).unwrap();
        let error = run.error.as_deref().unwrap();
        assert!(error.contains("Image validation could not be completed"));
        assert!(!error.contains(&private_path.to_string_lossy().to_string()));
        let event = state.agent_run_events.last().unwrap();
        let event_error = event.payload["error"].as_str().unwrap();
        assert_eq!(event_error, error);
        assert!(!event_error.contains(&private_path.to_string_lossy().to_string()));
        let raw_check = f
            .service
            .get_validation_check(
                &f.session,
                &checks
                    .iter()
                    .find(|check| check.kind == CadValidationCheckKind::Vlm)
                    .unwrap()
                    .id,
            )
            .unwrap()
            .unwrap();
        assert!(raw_check
            .error
            .as_deref()
            .unwrap()
            .contains(&private_path.to_string_lossy().to_string()));
    }

    #[test]
    fn older_same_revision_batch_settles_without_run_side_effects() {
        let f = fixture();
        let (old, checks) = create_batch(&f);
        let (_new, _) = create_batch(&f);
        start_all(&f, &checks);
        for check in &checks {
            f.service
                .complete_validation_check(
                    &f.session,
                    &check.id,
                    successful_check_report(&f, check),
                    true,
                )
                .unwrap();
        }
        let count = Arc::new(AtomicUsize::new(0));
        coordinator(&f, count.clone())
            .try_settle_batch(&f.session, &old.id)
            .unwrap();
        let state = f.service.get_session_state(&f.session).unwrap();
        assert!(state.workflow.outer_iterations.is_empty());
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert!(f
            .service
            .get_validation_batch(&f.session, &old.id)
            .unwrap()
            .unwrap()
            .settled_at
            .is_some());
    }

    #[test]
    fn terminal_unsettled_batch_is_settled_during_startup_recovery() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        start_all(&f, &checks);
        for check in &checks {
            if check.kind == CadValidationCheckKind::Dfm {
                f.service
                    .fail_validation_check(&f.session, &check.id, "slicer exited".into())
                    .unwrap();
            } else {
                f.service
                    .complete_validation_check(
                        &f.session,
                        &check.id,
                        successful_check_report(&f, check),
                        true,
                    )
                    .unwrap();
            }
        }
        let count = Arc::new(AtomicUsize::new(0));
        coordinator(&f, count.clone()).recover_startup().unwrap();
        let settled = f
            .service
            .get_validation_batch(&f.session, &batch.id)
            .unwrap()
            .unwrap();
        assert_eq!(settled.status, CadValidationBatchStatus::Failed);
        assert!(settled.settled_at.is_some());
        assert!(settled.effects_applied_at.is_some());
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    // test-meta: level=integration; requires=filesystem; purpose=contract,regression
    #[test]
    fn stale_revision_batch_settles_without_mutating_run_or_workflow() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        start_all(&f, &checks);
        for check in &checks {
            f.service
                .complete_validation_check(
                    &f.session,
                    &check.id,
                    successful_check_report(&f, check),
                    true,
                )
                .unwrap();
        }
        let next = f
            .service
            .update_model_source(UpdateModelSourceInput {
                session_id: f.session.clone(),
                source_language: CadSourceLanguage::Cadquery,
                source: "import cadquery as cq\nresult = cq.Workplane(\"XY\").sphere(2)".into(),
                parent_revision_id: Some(f.revision.clone()),
                parameters: None,
            })
            .unwrap()
            .revision_id;
        f.service
            .link_agent_run_output_revision(&f.session, &f.run, next)
            .unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        coordinator(&f, count.clone())
            .try_settle_batch(&f.session, &batch.id)
            .unwrap();
        let state = f.service.get_session_state(&f.session).unwrap();
        assert!(state.workflow.outer_iterations.is_empty());
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert!(f
            .service
            .get_validation_batch(&f.session, &batch.id)
            .unwrap()
            .unwrap()
            .settled_at
            .is_some());
    }

    #[test]
    fn cancelled_run_is_not_resurrected_by_terminal_batch() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        start_all(&f, &checks);
        for check in &checks {
            f.service
                .complete_validation_check(
                    &f.session,
                    &check.id,
                    successful_check_report(&f, check),
                    true,
                )
                .unwrap();
        }
        f.service
            .update_agent_run(
                &f.session,
                &f.run,
                Some(CadAgentRunStatus::Cancelled),
                Some(None),
                None,
                None,
                None,
            )
            .unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        coordinator(&f, count.clone())
            .try_settle_batch(&f.session, &batch.id)
            .unwrap();
        let state = f.service.get_session_state(&f.session).unwrap();
        assert_eq!(
            state
                .agent_runs
                .iter()
                .find(|run| run.id == f.run)
                .unwrap()
                .status,
            CadAgentRunStatus::Cancelled
        );
        assert!(state.workflow.outer_iterations.is_empty());
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn frozen_native_renderer_contract_is_readable_but_fails_without_evaluation() {
        let f = fixture();
        let (batch, checks) = create_batch(&f);
        let vlm = checks
            .into_iter()
            .find(|check| check.kind == CadValidationCheckKind::Vlm)
            .unwrap();
        let captured = Arc::new(Mutex::new(None));
        let coordinator = ValidationCoordinator::new(
            Arc::clone(&f.service),
            Arc::new(CapturingVlm {
                rendered_path: Arc::clone(&captured),
                input_contract: Arc::new(Mutex::new(None)),
            }),
            Arc::new(|_, _| Err("unexpected refinement".into())),
            f.cwd.clone(),
        )
        .unwrap();
        assert!(f.service.get_session_state(&f.session).is_ok());

        coordinator.execute_vlm_check(batch, vlm.clone()).await.unwrap();

        let failed = f.service.get_validation_check(&f.session, &vlm.id).unwrap().unwrap();
        assert_eq!(failed.status, CadValidationCheckStatus::Failed);
        assert!(failed.error.as_deref().unwrap().contains("retired native renderer"));
        assert_eq!(failed.input_contract, vlm.input_contract);
        assert!(failed.report.is_none());
        assert!(captured.lock().unwrap().is_none());
        assert!(coordinator.preview_render_broker.claim().unwrap().is_none());
        assert!(f.service.get_session_state(&f.session).is_ok());
    }

    // test-meta: level=integration; requires=filesystem,subprocess,cadquery; purpose=contract,regression
    #[tokio::test]
    async fn coordinator_hands_the_cached_browser_render_to_the_evaluator() {
        let root = std::env::temp_dir().join(format!(
            "coordinator-browser-render-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let service = Arc::new(SessionService::new(root.join("artifacts")));
        let session = service
            .create_session(CreateCadSessionInput::default())
            .unwrap()
            .session_id;
        let (run, _) = service
            .create_agent_run(
                &session,
                "Create a block".into(),
                None,
                Some("test".into()),
                None,
            )
            .unwrap();
        let revision = service
            .update_model_source(UpdateModelSourceInput {
                session_id: session.clone(),
                source_language: CadSourceLanguage::Cadquery,
                source: "import cadquery as cq\nresult = cq.Workplane('XY').box(8,9,10)".into(),
                parent_revision_id: None,
                parameters: None,
            })
            .unwrap()
            .revision_id;
        service
            .link_agent_run_output_revision(&session, &run.id, revision.clone())
            .unwrap();
        let execution = service
            .render_cadquery_revision(RenderCadqueryRevisionInput {
                session_id: session.clone(),
                revision_id: revision.clone(),
            })
            .await
            .unwrap();
        let saved = service.get_revision(&session, &revision).unwrap();
        let source = saved
            .artifacts
            .iter()
            .find(|artifact| {
                Some(artifact.id.as_str()) == execution.receipt.output_artifact_id.as_deref()
            })
            .unwrap()
            .clone();
        let preview = saved
            .artifacts
            .iter()
            .find(|artifact| artifact.kind == CadArtifactKind::PreviewMesh)
            .unwrap()
            .clone();
        let broker = PreviewRenderBroker::new(Arc::clone(&service));
        broker
            .enqueue(&session, &revision, &source, &preview)
            .unwrap();
        let job = broker.claim().unwrap().unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1536, 1536)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let rendered = broker
            .complete(
                super::super::preview_render::CompleteVlmPreviewRenderJobInput {
                    job_id: job.job_id,
                    png_base64: base64::engine::general_purpose::STANDARD.encode(png.into_inner()),
                },
            )
            .unwrap();
        let plan: Value = serde_json::from_str(include_str!(
            "../../../fixtures/contracts/cad_model_plan.v1.json"
        ))
        .unwrap();
        let source_path = source.metadata.as_ref().unwrap()["path"].clone();
        let source_sha = source.metadata.as_ref().unwrap()["sha256"].clone();
        let hash = "a".repeat(64);
        let renderer = json!({
            "renderer": super::super::preview_render::VLM_PREVIEW_RENDERER,
            "rendererEngine": super::super::preview_render::VLM_PREVIEW_RENDERER_ENGINE,
            "rendererVersion": super::super::preview_render::VLM_PREVIEW_RENDERER_VERSION,
            "viewMode": "9-view",
            "resolution": {"width":512,"height":512},
            "gridResolution": {"width":1536,"height":1536},
            "previewArtifact": preview,
        });
        let (batch, checks) = service
            .create_validation_batch(CadValidationBatchCreate {
                session_id: session.clone(),
                run_id: run.id.clone(),
                revision_id: revision.clone(),
                artifact_id: source.id.clone(),
                checks: vec![
                    CadValidationCheckCreate {
                        kind: CadValidationCheckKind::Structural,
                        input_contract: json!({
                            "contractType":"cadgen-ax.structural_check_input.v1",
                            "sessionId":session,"runId":run.id,"revisionId":revision,
                            "artifactId":source.id,"stl":{"path":source_path,"sha256":source_sha},
                            "sidecarPath":root.join("unused-structural"),"sidecarSha256":hash,
                        }),
                    },
                    CadValidationCheckCreate {
                        kind: CadValidationCheckKind::Dfm,
                        input_contract: json!({
                            "contractType":"cadgen-ax.dfm_check_input.v1",
                            "sessionId":session,"runId":run.id,"revisionId":revision,
                            "artifactId":source.id,"stl":{"path":source_path,"sha256":source_sha},
                            "skipReason":"not_configured",
                        }),
                    },
                    CadValidationCheckCreate {
                        kind: CadValidationCheckKind::Vlm,
                        input_contract: json!({
                            "contractType":"cadgen-ax.vlm_check_input.v2",
                            "sessionId":session,"runId":run.id,"revisionId":revision,
                            "artifactId":source.id,"kind":"vlm",
                            "request":{"text":"Create a block","referenceImages":[]},
                            "plan":plan,
                            "passThreshold":crate::validation_plane::contract::VLM_PASS_THRESHOLD,
                            "stl":{"path":source_path,"sha256":source_sha,"artifact":source},
                            "renderer":renderer,
                        }),
                    },
                ],
            })
            .unwrap();
        let vlm = checks
            .into_iter()
            .find(|check| check.kind == CadValidationCheckKind::Vlm)
            .unwrap();
        let captured = Arc::new(Mutex::new(None));
        let captured_contract = Arc::new(Mutex::new(None));
        let evaluator = Arc::new(CapturingVlm {
            rendered_path: Arc::clone(&captured),
            input_contract: Arc::clone(&captured_contract),
        });
        let coordinator = ValidationCoordinator::new_with_preview_render_broker(
            Arc::clone(&service),
            evaluator,
            Arc::new(|_, _| Ok(())),
            root,
            broker,
        )
        .unwrap();
        coordinator.execute_vlm_check(batch, vlm).await.unwrap();

        assert_eq!(
            captured.lock().unwrap().as_deref(),
            rendered.metadata.as_ref().unwrap()["path"]
                .as_str()
                .map(Path::new)
        );
        let captured_contract = captured_contract.lock().unwrap();
        assert_eq!(captured_contract.as_ref().unwrap().get("plan"), Some(&plan));
    }
}
