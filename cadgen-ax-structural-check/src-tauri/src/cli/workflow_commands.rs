use super::workflow_support::{
    committed_plan_for_run, require_exported_artifact, require_revision_in_session,
    with_tool_events,
};
use super::*;
use crate::protocol::{
    CadAgentRun, CadValidationBatchCreate, CadValidationCheckCreate, CadValidationCheckKind,
    CheckRequirementsInput, RequirementCheckReport, RequirementCheckStatus,
};
use crate::validation_plane::contract::{
    VlmReferenceImage, VlmRequest, CHECK_INPUT_CONTRACT_TYPE_V2, VLM_PASS_THRESHOLD,
};
use std::path::Path;

pub(super) fn finalize(
    args: &ParsedArgs,
    service: &SessionService,
    app_data_dir: &PathBuf,
) -> CliResult<CommandOutput> {
    if args.optional("renderer-sidecar").is_some() {
        return Err(CliError::invalid_input(
            "--renderer-sidecar was removed; VLM validation uses the MeshPreview browser renderer.",
        ));
    }
    let session_id = resolve_session_id(args, service)?;
    let run_id = resolve_active_run_id(args, service, &session_id)?;
    ensure_run_belongs_to_session(service, &session_id, &run_id)?;
    let revision_id = resolve_active_revision_id(args, service, &session_id)?;
    if args.optional("pass-threshold").is_some() {
        return Err(CliError::invalid_input(
            "--pass-threshold is no longer configurable; VLM passing requires at least 7/9 total and 2/3 in every subscore.",
        ));
    }
    let pass_threshold = VLM_PASS_THRESHOLD;
    require_revision_in_session(service, &session_id, &revision_id)?;
    let revision = service
        .get_revision(&session_id, &revision_id)
        .map_err(CliError::storage)?;
    if revision.source_language == CadSourceLanguage::Openscad {
        return Err(CliError::precondition_failed(
            "OpenSCAD revisions are read-only; finalization and validation regeneration are unavailable.",
        ));
    }

    with_tool_events(
        service,
        "cadgen-ax-finalize",
        &session_id,
        Some(&run_id),
        Some(revision_id.clone()),
        || {
            let workflow_plan = committed_plan_for_run(service, &session_id, &run_id)?;
            validate_plan(&workflow_plan.plan)?;
            let run = service
                .get_agent_run(&session_id, &run_id)
                .map_err(CliError::storage)?
                .ok_or_else(|| CliError::not_found(format!("Agent run not found: {run_id}")))?;
            let request = frozen_vlm_request(service, &session_id, &run)?;

            let (export, _state) = service
                .export_artifact(ExportArtifactInput {
                    session_id: session_id.clone(),
                    revision_id: Some(revision_id.clone()),
                    format: "stl".to_string(),
                })
                .map_err(CliError::storage)?;
            let final_artifact = require_exported_artifact(export)?;
            let stl_path =
                super::artifacts::artifact_filesystem_path(app_data_dir, &final_artifact)
                    .ok_or_else(|| {
                        CliError::invalid_input(
                            "Final STL artifact metadata is missing path or relativePath.",
                        )
                    })?;
            require_existing_absolute_file(Path::new(&stl_path), "Final STL artifact")?;
            let stl_sha256 = final_artifact
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("sha256"))
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    CliError::invalid_input("Final STL artifact metadata is missing sha256.")
                })?;
            let actual_sha256 = storage::sha256_hex(
                &std::fs::read(&stl_path).map_err(|error| CliError::storage(error.to_string()))?,
            );
            if actual_sha256 != stl_sha256 {
                return Err(CliError::invalid_input(format!(
                    "Final STL artifact hash mismatch: expected {stl_sha256}, received {actual_sha256}."
                )));
            }

            let structural_sidecar = resolve_frozen_executable(
                args.optional("sidecar"),
                "CADGEN_AX_STRUCTURAL_ANCHOR_PATH",
                "cadgen-ax-structural-anchor",
                "Structural sidecar",
            )?;
            let dfm_inputs = crate::dfm::prepare_evaluation_inputs(
                app_data_dir,
                args.optional("prusaslicer-path"),
                args.optional("dfm-profile"),
            )
            .map_err(CliError::invalid_input)?;

            let common = json!({
                "sessionId": session_id,
                "runId": run_id,
                "revisionId": revision_id,
                "artifactId": final_artifact.id,
                "stl": {
                    "path": stl_path,
                    "sha256": stl_sha256,
                    "artifact": final_artifact,
                },
                "plan": workflow_plan.plan,
            });
            let structural_input = extend_contract(
                &common,
                "cadgen-ax.structural_check_input.v1",
                json!({
                    "sidecarPath": structural_sidecar,
                    "sidecarSha256": executable_sha256(&structural_sidecar)?,
                }),
            )?;
            let dfm_input = extend_contract(
                &common,
                "cadgen-ax.dfm_check_input.v1",
                match dfm_inputs {
                    Some(prepared) => json!({"prepared": prepared}),
                    None => json!({"skipReason": "not_configured"}),
                },
            )?;
            let renderer_contract = {
                let request_id = final_artifact
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("requestId"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CliError::invalid_input("Final STL artifact metadata is missing requestId.")
                    })?;
                let preview_artifact = revision
                    .artifacts
                    .iter()
                    .find(|artifact| {
                        artifact.kind == CadArtifactKind::PreviewMesh
                            && matches!(artifact.format.as_str(), "cadmesh" | "glb")
                            && artifact.deleted_at.is_none()
                            && artifact
                                .metadata
                                .as_ref()
                                .and_then(|metadata| metadata.get("requestId"))
                                .and_then(Value::as_str)
                                == Some(request_id)
                    })
                    .ok_or_else(|| {
                        CliError::precondition_failed(
                            "Final STL artifact has no matching MeshPreview artifact.",
                        )
                    })?
                    .clone();
                service
                    .read_preview_mesh_binary(&preview_artifact.id)
                    .map_err(CliError::invalid_input)?;
                json!({
                    "renderer": {
                        "renderer": crate::validation_plane::preview_render::VLM_PREVIEW_RENDERER,
                        "rendererEngine": crate::validation_plane::preview_render::VLM_PREVIEW_RENDERER_ENGINE,
                        "rendererVersion": crate::validation_plane::preview_render::VLM_PREVIEW_RENDERER_VERSION,
                        "viewMode": "9-view",
                        "resolution": { "width": 512, "height": 512 },
                        "gridResolution": {
                            "width": crate::validation_plane::preview_render::VLM_PREVIEW_RENDER_GRID_WIDTH,
                            "height": crate::validation_plane::preview_render::VLM_PREVIEW_RENDER_GRID_HEIGHT,
                        },
                        "previewArtifact": preview_artifact,
                    }
                })
            };
            let vlm_input = extend_contract(
                &common,
                CHECK_INPUT_CONTRACT_TYPE_V2,
                merge_json_objects(
                    json!({
                        "kind": "vlm",
                        "request": request,
                        "passThreshold": pass_threshold,
                    }),
                    renderer_contract,
                )?,
            )?;

            // Requirement verdicts are reported, never a reason to fail finalize;
            // the report is a separate record from the validation batch.
            let requirement_checks =
                check_requirements(service, &session_id, &revision_id)?.map(summarize_checks);
            let (batch, checks) = service
                .create_validation_batch(CadValidationBatchCreate {
                    session_id: session_id.clone(),
                    run_id: run_id.clone(),
                    revision_id: revision_id.clone(),
                    artifact_id: final_artifact.id.clone(),
                    checks: vec![
                        CadValidationCheckCreate {
                            kind: CadValidationCheckKind::Structural,
                            input_contract: structural_input,
                        },
                        CadValidationCheckCreate {
                            kind: CadValidationCheckKind::Dfm,
                            input_contract: dfm_input,
                        },
                        CadValidationCheckCreate {
                            kind: CadValidationCheckKind::Vlm,
                            input_contract: vlm_input,
                        },
                    ],
                })
                .map_err(CliError::storage)?;
            let check_ids = checks
                .iter()
                .map(|check| json!({"id": check.id, "kind": check.kind, "status": check.status}))
                .collect::<Vec<_>>();
            Ok(CommandOutput {
                revision_id: Some(revision_id.clone()),
                event_payload: json!({
                    "runId": run_id,
                    "revisionId": revision_id,
                    "artifactId": final_artifact.id,
                    "batchId": batch.id,
                    "batchStatus": batch.status,
                    "checks": check_ids,
                    "attempt": batch.attempt,
                    "requirementChecks": requirement_checks.as_ref().map(|summary| json!({
                        "status": summary["status"],
                        "passed": summary["passed"],
                        "failed": summary["failed"],
                        "unverified": summary["unverified"],
                    })),
                    "nextAction": "validation_queued"
                }),
                data: json!({
                    "contractType": "cadgen-ax.finalization.v2",
                    "runId": run_id,
                    "revisionId": revision_id,
                    "artifactId": final_artifact.id,
                    "finalArtifact": final_artifact,
                    "artifactPaths": artifact_paths([&final_artifact].into_iter()),
                    "locked": true,
                    "validationBatch": batch,
                    "validationChecks": checks,
                    "requirementChecks": requirement_checks,
                    "nextAction": "validation_queued",
                    "next_action": "validation_queued"
                }),
            })
        },
    )
}

/// Checks the finalized revision against the session's latest requirement
/// set and stores the report; `None` without a set. A check that could not
/// produce verdicts is a stored `failed` report, not an error. Errors remain
/// only for an inconsistent revision (no successful CadQuery execution after
/// its STL export) or storage failures, and they fail finalize before the
/// validation batch is created.
fn check_requirements(
    service: &SessionService,
    session_id: &str,
    revision_id: &str,
) -> CliResult<Option<RequirementCheckReport>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            CliError::runtime(format!("Cannot start requirement check runtime: {error}"))
        })?;
    runtime
        .block_on(service.check_requirements(CheckRequirementsInput {
            session_id: session_id.to_string(),
            revision_id: revision_id.to_string(),
        }))
        .map_err(|error| {
            let message = format!("Requirement check could not run: {}", error.message);
            let mut cli_error = if error.kind == "invalid_request" {
                CliError::precondition_failed(message)
            } else {
                CliError::storage(message)
            };
            cli_error.details = Some(json!(error));
            cli_error
        })
}

/// Per-requirement verdicts for the modeling agent; the stored report keeps
/// measurements and mappings (`cadgen-ax-measure --action requirements-check-read`).
fn summarize_checks(report: RequirementCheckReport) -> Value {
    let count = |status: RequirementCheckStatus| {
        report
            .results
            .iter()
            .filter(|result| result.status == status)
            .count()
    };
    let mut summary = json!({
        "status": report.status,
        "requirementSetVersion": report.requirement_set_version,
        "passed": count(RequirementCheckStatus::Passed),
        "failed": count(RequirementCheckStatus::Failed),
        "unverified": count(RequirementCheckStatus::Unverified),
        "results": report.results.iter().map(|result| {
            let mut entry = json!({"requirementId": result.requirement_id, "status": result.status});
            if let Some(reason) = result.reason {
                entry["reason"] = json!(reason);
            }
            if let Some(detail) = &result.detail {
                entry["detail"] = json!(detail);
            }
            entry
        }).collect::<Vec<_>>(),
    });
    if let Some(error) = report.error {
        summary["error"] = json!(error);
    }
    summary
}

fn frozen_vlm_request(
    service: &SessionService,
    session_id: &str,
    run: &CadAgentRun,
) -> CliResult<VlmRequest> {
    if run.session_id != session_id {
        return Err(CliError::invalid_input(
            "Agent run session does not match VLM request session.",
        ));
    }
    let reference_images = service
        .resolve_agent_run_input_images(session_id, &run.id)
        .map_err(CliError::invalid_input)?
        .into_iter()
        .map(|image| {
            let path = image.path.to_str().ok_or_else(|| {
                CliError::invalid_input("Managed agent input image path is not valid UTF-8.")
            })?;
            Ok(VlmReferenceImage {
                image_id: image.manifest.id,
                sha256: image.manifest.sha256,
                media_type: image.manifest.media_type,
                path: path.to_string(),
            })
        })
        .collect::<CliResult<Vec<_>>>()?;
    VlmRequest::validated(
        (!run.prompt.trim().is_empty()).then_some(run.prompt.clone()),
        reference_images,
    )
    .map_err(CliError::invalid_input)
}

fn require_existing_absolute_file(path: &Path, label: &str) -> CliResult<()> {
    if !path.is_absolute() {
        return Err(CliError::invalid_input(format!(
            "{label} path must be absolute."
        )));
    }
    let metadata = std::fs::metadata(path)
        .map_err(|error| CliError::invalid_input(format!("{label} is unavailable: {error}")))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(CliError::invalid_input(format!(
            "{label} must be a non-empty file: {}",
            path.display()
        )));
    }
    Ok(())
}

fn resolve_frozen_executable(
    explicit: Option<&str>,
    environment_key: &str,
    executable_name: &str,
    label: &str,
) -> CliResult<String> {
    #[cfg(not(debug_assertions))]
    let configured = {
        let _ = environment_key;
        match explicit {
            Some(path) => Some(PathBuf::from(path)),
            None => Some(
                crate::runtime::distribution::installed()
                    .and_then(|runtime| runtime.executable(executable_name))
                    .map_err(|error| CliError::runtime(error.to_string()))?,
            ),
        }
    };
    #[cfg(debug_assertions)]
    let configured = explicit
        .map(PathBuf::from)
        .or_else(|| std::env::var(environment_key).ok().map(PathBuf::from));
    let path = if let Some(path) = configured {
        path
    } else {
        let platform_name = if cfg!(target_os = "windows") {
            format!("{executable_name}.exe")
        } else {
            executable_name.to_string()
        };
        let adjacent = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.join(&platform_name)))
            .filter(|path| path.is_file());
        adjacent
            .or_else(|| {
                std::env::var_os("PATH").and_then(|paths| {
                    std::env::split_paths(&paths)
                        .map(|directory| directory.join(&platform_name))
                        .find(|candidate| candidate.is_file())
                })
            })
            .ok_or_else(|| {
                CliError::invalid_input(format!(
                    "{label} could not be resolved to an existing executable before queueing."
                ))
            })?
    };
    let path = std::fs::canonicalize(&path).map_err(|error| {
        CliError::invalid_input(format!(
            "Failed to resolve {label} {}: {error}",
            path.display()
        ))
    })?;
    require_existing_absolute_file(&path, label)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(&path)
            .map_err(|error| CliError::invalid_input(error.to_string()))?
            .permissions()
            .mode()
            & 0o111
            == 0
        {
            return Err(CliError::invalid_input(format!(
                "{label} is not executable: {}",
                path.display()
            )));
        }
    }
    Ok(path.to_string_lossy().to_string())
}

#[cfg(test)]
mod image_input_tests {
    // test-meta: level=integration; requires=filesystem; purpose=contract
    use super::frozen_vlm_request;
    use crate::protocol::{CreateAgentRunImageInput, CreateCadSessionInput};
    use crate::session_service::SessionService;
    use crate::storage::{self, StorageLayout};
    use base64::Engine;
    use std::io::Cursor;

    // test-meta: level=integration; requires=filesystem,sqlite; purpose=contract
    #[test]
    fn finalization_request_freezes_text_or_exact_run_linked_image() {
        let app_data_dir = std::env::temp_dir().join(format!(
            "cadgen-ax-finalize-image-input-{}",
            uuid::Uuid::new_v4()
        ));
        let layout = StorageLayout::from_app_data_dir(app_data_dir);
        storage::initialize_storage(&layout).unwrap();
        let service = SessionService::new(layout.artifact_root().to_path_buf());
        let session = service
            .create_session(CreateCadSessionInput::default())
            .unwrap();
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1, 1)
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let image_run = service
            .create_agent_run_with_user_message(
                &session.session_id,
                String::new(),
                vec![CreateAgentRunImageInput {
                    file_name: "drawing.png".to_string(),
                    media_type: "image/png".to_string(),
                    contents_base64: base64::engine::general_purpose::STANDARD
                        .encode(encoded.into_inner()),
                }],
                None,
                Some("codex".to_string()),
                None,
                None,
            )
            .unwrap()
            .0;
        let resolved = service
            .resolve_agent_run_input_images(&session.session_id, &image_run.id)
            .unwrap();

        let request = frozen_vlm_request(&service, &session.session_id, &image_run).unwrap();

        assert_eq!(request.text, None);
        assert_eq!(request.reference_images.len(), 1);
        assert_eq!(
            request.reference_images[0].image_id,
            resolved[0].manifest.id
        );
        assert_eq!(
            request.reference_images[0].sha256,
            resolved[0].manifest.sha256
        );
        assert_eq!(request.reference_images[0].media_type, "image/png");
        assert_eq!(
            request.reference_images[0].path,
            resolved[0].path.to_string_lossy()
        );

        std::fs::write(&resolved[0].path, b"tampered").unwrap();
        assert!(
            frozen_vlm_request(&service, &session.session_id, &image_run)
                .unwrap_err()
                .message
                .contains("byte count")
        );
    }

    #[test]
    fn finalization_text_only_request_has_no_reference_images() {
        let artifact_root = std::env::temp_dir().join(format!(
            "cadgen-ax-finalize-text-input-{}",
            uuid::Uuid::new_v4()
        ));
        let service = SessionService::new(artifact_root);
        let session = service
            .create_session(CreateCadSessionInput::default())
            .unwrap();
        let run = service
            .create_agent_run(
                &session.session_id,
                "Create a cube.".to_string(),
                None,
                Some("codex".to_string()),
                None,
            )
            .unwrap()
            .0;

        let request = frozen_vlm_request(&service, &session.session_id, &run).unwrap();

        assert_eq!(request.text.as_deref(), Some("Create a cube."));
        assert!(request.reference_images.is_empty());
    }
}

fn extend_contract(common: &Value, contract_type: &str, extra: Value) -> CliResult<Value> {
    let mut contract = common
        .as_object()
        .cloned()
        .ok_or_else(|| CliError::storage("Validation common input is not an object."))?;
    contract.insert("contractType".into(), Value::String(contract_type.into()));
    let extra = extra
        .as_object()
        .ok_or_else(|| CliError::storage("Validation input extension is not an object."))?;
    for (key, value) in extra {
        contract.insert(key.clone(), value.clone());
    }
    Ok(Value::Object(contract))
}

fn merge_json_objects(mut left: Value, right: Value) -> CliResult<Value> {
    let left = left
        .as_object_mut()
        .ok_or_else(|| CliError::storage("Validation input extension is not an object."))?;
    let right = right
        .as_object()
        .ok_or_else(|| CliError::storage("Validation renderer contract is not an object."))?;
    left.extend(right.clone());
    Ok(Value::Object(left.clone()))
}

fn executable_sha256(path: &str) -> CliResult<String> {
    Ok(storage::sha256_hex(&std::fs::read(path).map_err(
        |error| {
            CliError::invalid_input(format!("Failed to fingerprint executable {path}: {error}"))
        },
    )?))
}
