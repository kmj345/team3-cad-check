//! Observe relations between bodies of one revision. Results are returned to
//! the caller only; no artifact, revision or session state changes.
use super::*;
use crate::runtime::body_relations::{
    self as relations, RelationBodyBrep, RelationGeometry, RelationPair,
};
use std::collections::BTreeSet;
use std::io::Read;

const MAX_BREP_BYTES: u64 = crate::runtime::cadquery::MAX_EXACT_BYTES;

/// One requested pair after its targets were expanded into body pairs.
struct ExpandedPair {
    condition: Option<BodyRelationCondition>,
    body_pairs: Vec<(u32, u32)>,
}

/// Where the bodies of the observed execution come from.
enum RelationSource<'a> {
    Labeled(&'a CadBodyLabelManifest),
    Exact(Box<ExactBrepRecord>),
}

/// The final exact BREP of an unlabelled execution.
pub(super) struct ExactBrepRecord {
    pub(super) artifact: CadArtifact,
    pub(super) sha256: String,
    pub(super) body_count: u32,
}

/// The revision one read-only body observation reads.
#[derive(Clone, Copy)]
pub(super) struct ObservedRevision<'a> {
    pub(super) request_id: &'a str,
    pub(super) session_id: &'a str,
    pub(super) revision_id: &'a str,
}

impl<'a> From<&'a ObserveBodyRelationsInput> for ObservedRevision<'a> {
    fn from(input: &'a ObserveBodyRelationsInput) -> Self {
        Self {
            request_id: &input.request_id,
            session_id: &input.session_id,
            revision_id: &input.revision_id,
        }
    }
}

impl SessionService {
    pub async fn observe_body_relations(
        &self,
        input: ObserveBodyRelationsInput,
    ) -> Result<BodyRelationsResult, MeasurementError> {
        let request_id = input.request_id.as_str();
        validate_relation_request(&input)?;
        let receipt = self.relation_receipt((&input).into())?;
        let source = match receipt.body_labels.as_ref() {
            Some(manifest) => {
                manifest.validate().map_err(|error| {
                    relation_error(
                        request_id,
                        "snapshot_mismatch",
                        format!("Recorded body label manifest is invalid: {error}"),
                    )
                })?;
                RelationSource::Labeled(manifest)
            }
            None => {
                reject_label_targets(&input)?;
                RelationSource::Exact(Box::new(self.relation_exact_brep((&input).into(), &receipt)?))
            }
        };
        let (manifest, body_count) = match &source {
            RelationSource::Labeled(manifest) => (Some(*manifest), manifest.bodies.len() as u32),
            RelationSource::Exact(exact) => (None, exact.body_count),
        };
        let resolve = |target: &BodyRelationTarget| {
            resolve_target(request_id, &input.revision_id, target, manifest, body_count)
        };
        let mut expanded = Vec::with_capacity(input.pairs.len());
        let mut bodies = BTreeSet::new();
        for (index, pair) in input.pairs.iter().enumerate() {
            let left = resolve(&pair.left)?;
            let right = resolve(&pair.right)?;
            bodies.extend(left.iter().chain(&right).copied());
            let body_pairs = expand(&left, &right);
            if body_pairs.is_empty() {
                return Err(MeasurementError::invalid_request(
                    request_id,
                    format!(
                        "Relation pair {index} ({} and {}) resolves only to the same body; there is nothing to observe.",
                        describe(&pair.left),
                        describe(&pair.right)
                    ),
                ));
            }
            expanded.push(ExpandedPair {
                condition: pair.condition.clone(),
                body_pairs,
            });
        }
        if bodies.len() > MAX_BODY_RELATION_BODIES {
            return Err(MeasurementError::invalid_request(
                request_id,
                format!(
                    "Relation request resolves {} distinct bodies; the limit is {MAX_BODY_RELATION_BODIES}.",
                    bodies.len()
                ),
            ));
        }
        let total_pairs = expanded
            .iter()
            .map(|pair| pair.body_pairs.len())
            .sum::<usize>();
        if total_pairs > MAX_BODY_RELATION_BODY_PAIRS {
            return Err(MeasurementError::invalid_request(
                request_id,
                format!(
                    "Relation request expands to {total_pairs} body pairs; the limit is {MAX_BODY_RELATION_BODY_PAIRS}."
                ),
            ));
        }

        let pairs = expanded
            .iter()
            .flat_map(|pair| {
                pair.body_pairs.iter().map(|(left, right)| RelationPair {
                    left: *left,
                    right: *right,
                    condition: pair.condition.clone(),
                })
            })
            .collect::<Vec<_>>();
        let observed = match &source {
            RelationSource::Labeled(manifest) => {
                let records =
                    self.relation_body_breps((&input).into(), &receipt, manifest, &bodies)?;
                check_brep_budget(
                    request_id,
                    records.iter().map(|(artifact, _, _)| artifact.bytes),
                )?;
                let mut contents = Vec::with_capacity(records.len());
                for (artifact, number, sha256) in &records {
                    contents.push(self.read_relation_brep(
                        request_id,
                        artifact,
                        sha256,
                        &format!("Body {number} BREP"),
                    )?);
                }
                let geometry = RelationGeometry::BodyBreps(
                    records
                        .iter()
                        .zip(&contents)
                        .map(|((_, number, sha256), bytes)| RelationBodyBrep {
                            body_number: *number,
                            bytes,
                            sha256,
                        })
                        .collect(),
                );
                self.run_relations(request_id, &geometry, &pairs).await?
            }
            RelationSource::Exact(exact) => {
                check_brep_budget(request_id, [exact.artifact.bytes])?;
                let bytes = self.read_relation_brep(
                    request_id,
                    &exact.artifact,
                    &exact.sha256,
                    "Exact BREP",
                )?;
                let geometry = RelationGeometry::ExactBrep {
                    bytes: &bytes,
                    sha256: &exact.sha256,
                    body_count: exact.body_count,
                    body_numbers: bodies.iter().copied().collect(),
                };
                self.run_relations(request_id, &geometry, &pairs).await?
            }
        };

        let body = |body_number: u32| BodyRelationBody {
            body_number,
            label: manifest.map(|manifest| manifest.bodies[body_number as usize - 1].label.clone()),
        };
        let mut observed = observed.into_iter();
        let mut results = Vec::with_capacity(total_pairs);
        for (pair_index, pair) in expanded.iter().enumerate() {
            for (left, right) in &pair.body_pairs {
                let relation = observed.next().ok_or_else(|| {
                    relation_error(
                        request_id,
                        "invalid_output",
                        "Body relation worker omitted a requested body pair.",
                    )
                })?;
                results.push(BodyRelationResult {
                    pair_index,
                    left: body(*left),
                    right: body(*right),
                    condition: pair.condition.clone(),
                    status: relation.status,
                    relation: relation.relation,
                    min_distance_mm: relation.min_distance_mm,
                    overlap_volume_mm3: relation.overlap_volume_mm3,
                    cause: relation.cause,
                });
            }
        }
        Ok(BodyRelationsResult {
            request_id: input.request_id.clone(),
            session_id: input.session_id.clone(),
            revision_id: input.revision_id.clone(),
            execution_request_id: receipt.request_id.clone(),
            geometry_source: if manifest.is_some() {
                BodyRelationGeometrySource::BodyBrep
            } else {
                BodyRelationGeometrySource::ExactBrep
            },
            tolerances: relations::tolerances(),
            results,
        })
    }

    async fn run_relations(
        &self,
        request_id: &str,
        geometry: &RelationGeometry<'_>,
        pairs: &[RelationPair],
    ) -> Result<Vec<relations::ObservedRelation>, MeasurementError> {
        Ok(relations::observe(
            &self.exact_query_runtime,
            self.measurement_job_group.path(),
            request_id,
            geometry,
            pairs,
        )
        .await?)
    }

    /// The revision's latest successful CadQuery execution.
    pub(super) fn relation_receipt(
        &self,
        input: ObservedRevision<'_>,
    ) -> Result<CadqueryExecutionReceipt, MeasurementError> {
        let request_id = input.request_id;
        let state = self.inner.lock().map_err(|_| {
            relation_error(
                request_id,
                "query_failed",
                "Stored session state is unavailable; retry the relation request.",
            )
        })?;
        require_session(&state, input.session_id)
            .and_then(|_| validate_revision_session(&state, input.session_id, input.revision_id))
            .map_err(|error| MeasurementError::invalid_request(request_id, error))?;
        let revision = require_revision(&state, input.revision_id)
            .map_err(|error| MeasurementError::invalid_request(request_id, error))?;
        if revision.source_language != CadSourceLanguage::Cadquery
            || revision.backend != CadRuntimeKind::CadqueryLocal
        {
            return Err(MeasurementError::invalid_request(
                request_id,
                format!("Revision {} is not a CadQuery revision.", revision.id),
            ));
        }
        let receipt = revision
            .cadquery_executions
            .iter()
            .rev()
            .find(|receipt| receipt.status == CadqueryExecutionStatus::Succeeded)
            .ok_or_else(|| {
                MeasurementError::invalid_request(
                    request_id,
                    format!(
                        "Revision {} has no successful CadQuery execution.",
                        revision.id
                    ),
                )
            })?;
        if receipt.session_id != revision.session_id
            || receipt.revision_id != revision.id
            || receipt.source_hash != revision.source_hash
            || receipt
                .runtime
                .as_ref()
                .is_none_or(|runtime| runtime.units != "mm")
        {
            return Err(relation_error(
                request_id,
                "snapshot_mismatch",
                "Recorded execution provenance does not match its revision.",
            ));
        }
        Ok(receipt.clone())
    }

    /// Resolves the final exact BREP of the execution's feature trace, the
    /// geometry `prepare` snapshots measure, without reading its content.
    pub(super) fn relation_exact_brep(
        &self,
        input: ObservedRevision<'_>,
        receipt: &CadqueryExecutionReceipt,
    ) -> Result<ExactBrepRecord, MeasurementError> {
        let request_id = input.request_id;
        let stored = |message: String| relation_error(request_id, "snapshot_mismatch", message);
        let (_, _, document) = self
            .resolve_feature_trace(
                input.session_id,
                input.revision_id,
                &receipt.request_id,
                &receipt.source_hash,
            )
            .map_err(stored)?;
        if document.status != "succeeded" {
            return Err(stored(
                "Recorded execution has no successful feature record.".into(),
            ));
        }
        let final_id = document
            .final_snapshot_id
            .clone()
            .ok_or_else(|| stored("Recorded execution has no final exact BREP.".into()))?;
        let (_, _, _, snapshot, artifact) = self
            .resolve_feature_snapshot_record(&ReadFeatureSnapshotPreviewInput {
                session_id: input.session_id.to_string(),
                revision_id: input.revision_id.to_string(),
                request_id: receipt.request_id.clone(),
                source_hash: receipt.source_hash.clone(),
                snapshot_id: final_id,
            })
            .map_err(stored)?;
        {
            let state = self.inner.lock().map_err(|_| {
                relation_error(
                    request_id,
                    "query_failed",
                    "Stored session state is unavailable; retry the relation request.",
                )
            })?;
            if state.artifacts.get(&artifact.id) != Some(&artifact) {
                return Err(stored(
                    "Final exact BREP manifest conflicts with stored state.".into(),
                ));
            }
        }
        Ok(ExactBrepRecord {
            artifact,
            sha256: snapshot.sha256,
            body_count: snapshot.bodies.len() as u32,
        })
    }

    /// Per-body BREP artifacts of `bodies`, in body number order.
    pub(super) fn relation_body_breps(
        &self,
        input: ObservedRevision<'_>,
        receipt: &CadqueryExecutionReceipt,
        manifest: &CadBodyLabelManifest,
        bodies: &BTreeSet<u32>,
    ) -> Result<Vec<(CadArtifact, u32, String)>, MeasurementError> {
        let request_id = input.request_id;
        let state = self.inner.lock().map_err(|_| {
            relation_error(
                request_id,
                "query_failed",
                "Stored session state is unavailable; retry the relation request.",
            )
        })?;
        let revision = require_revision(&state, input.revision_id)
            .map_err(|error| MeasurementError::invalid_request(request_id, error))?;
        bodies
            .iter()
            .map(|number| {
                let body = &manifest.bodies[*number as usize - 1];
                let invalid = || {
                    relation_error(
                        request_id,
                        "snapshot_mismatch",
                        format!("Body {number} BREP provenance does not match its execution."),
                    )
                };
                let artifact = revision
                    .artifacts
                    .iter()
                    .find(|artifact| artifact.id == body.artifact_id)
                    .ok_or_else(invalid)?;
                let metadata = artifact.metadata.as_ref();
                let text = |key: &str| metadata.and_then(|m| m.get(key)).and_then(Value::as_str);
                if artifact.kind != CadArtifactKind::Brep
                    || artifact.format != "brep"
                    || artifact.revision_id != revision.id
                    || artifact.revision_hash != receipt.source_hash
                    || text("bodyLabelRole") != Some("body")
                    || metadata
                        .and_then(|m| m.get("bodyNumber"))
                        .and_then(Value::as_u64)
                        != Some(u64::from(*number))
                    || text("bodyLabel") != Some(body.label.as_str())
                    || text("requestId") != Some(receipt.request_id.as_str())
                    || text("sha256") != Some(body.sha256.as_str())
                    || state.artifacts.get(&artifact.id) != Some(artifact)
                {
                    return Err(invalid());
                }
                Ok((artifact.clone(), *number, body.sha256.clone()))
            })
            .collect()
    }

    /// Reads a recorded BREP from managed storage. Content that differs from
    /// the recorded size or SHA-256 is a hash mismatch.
    pub(super) fn read_relation_brep(
        &self,
        request_id: &str,
        artifact: &CadArtifact,
        sha256: &str,
        what: &str,
    ) -> Result<Vec<u8>, MeasurementError> {
        let failed = |message: String| relation_error(request_id, "query_failed", message);
        let io = |action: &str, error: std::io::Error| {
            failed(format!(
                "Cannot {action} {what} ({:?}, OS code {:?}).",
                error.kind(),
                error.raw_os_error()
            ))
        };
        if artifact.deleted_at.is_some() || artifact.missing_at.is_some() {
            return Err(failed(format!("{what} is deleted or missing.")));
        }
        let path = self
            .artifact_manifest_path(artifact)
            .map_err(|_| failed(format!("{what} path manifest is invalid.")))?;
        let root = fs::canonicalize(self.storage_layout.artifact_root())
            .map_err(|error| io("resolve the managed root of", error))?;
        let path = fs::canonicalize(&path).map_err(|error| io("resolve", error))?;
        if !path.starts_with(&root) {
            return Err(failed(format!("{what} is outside managed storage.")));
        }
        let mut file = fs::File::open(&path).map_err(|error| io("open", error))?;
        if !file
            .metadata()
            .map_err(|error| io("inspect", error))?
            .is_file()
        {
            return Err(failed(format!("{what} is not a regular file.")));
        }
        let mut bytes = Vec::new();
        file.by_ref()
            .take(MAX_BREP_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| io("read", error))?;
        if artifact.bytes != Some(bytes.len() as u64) || storage::sha256_hex(&bytes) != sha256 {
            return Err(relation_error(
                request_id,
                "hash_mismatch",
                format!("{what} changed or is corrupt; it no longer matches its recorded sha256."),
            ));
        }
        Ok(bytes)
    }
}

pub(super) fn relation_error(request_id: &str, kind: &str, message: impl Into<String>) -> MeasurementError {
    MeasurementError {
        kind: kind.into(),
        message: message.into(),
        request_id: Some(request_id.into()),
    }
}

/// Checks everything that needs no stored state.
fn validate_relation_request(input: &ObserveBodyRelationsInput) -> Result<(), MeasurementError> {
    let request_id = input.request_id.as_str();
    let invalid = |message: String| MeasurementError::invalid_request(request_id, message);
    if Uuid::parse_str(request_id)
        .map(|uuid| uuid.to_string() != request_id)
        .unwrap_or(true)
    {
        return Err(invalid(
            "Relation requestId must be a canonical UUID.".into(),
        ));
    }
    if !(1..=MAX_BODY_RELATION_PAIRS).contains(&input.pairs.len()) {
        return Err(invalid(format!(
            "Relation requests need 1 to {MAX_BODY_RELATION_PAIRS} pairs; got {}.",
            input.pairs.len()
        )));
    }
    for (index, pair) in input.pairs.iter().enumerate() {
        for target in [&pair.left, &pair.right] {
            if target.label.is_some() == target.body_number.is_some() {
                return Err(invalid(format!(
                    "Relation pair {index} target must name exactly one of label or bodyNumber."
                )));
            }
        }
        if let Some(BodyRelationCondition::MinClearance { mm }) = pair.condition {
            if !mm.is_finite() || mm < 0.0 {
                return Err(invalid(format!(
                    "Relation pair {index} minClearance mm must be a finite, nonnegative distance in millimeters; got {mm}."
                )));
            }
        }
    }
    Ok(())
}

fn reject_label_targets(input: &ObserveBodyRelationsInput) -> Result<(), MeasurementError> {
    let label = input
        .pairs
        .iter()
        .flat_map(|pair| [&pair.left, &pair.right])
        .find_map(|target| target.label.as_deref());
    match label {
        Some(label) => Err(MeasurementError::invalid_request(
            &input.request_id,
            format!(
                "Revision {} has no body labels, so label {label:?} cannot be resolved; select bodies by bodyNumber.",
                input.revision_id
            ),
        )),
        None => Ok(()),
    }
}

/// Body numbers one target selects, in manifest order.
fn resolve_target(
    request_id: &str,
    revision_id: &str,
    target: &BodyRelationTarget,
    manifest: Option<&CadBodyLabelManifest>,
    body_count: u32,
) -> Result<Vec<u32>, MeasurementError> {
    let invalid = |message: String| MeasurementError::invalid_request(request_id, message);
    match (&target.label, target.body_number, manifest) {
        (Some(label), None, Some(manifest)) => manifest
            .labels
            .iter()
            .find(|entry| &entry.label == label)
            .map(|entry| entry.body_numbers.clone())
            .ok_or_else(|| {
                invalid(format!(
                    "Body label {label:?} is not part of revision {revision_id}."
                ))
            }),
        (Some(label), None, None) => Err(invalid(format!(
            "Revision {revision_id} has no body labels, so label {label:?} cannot be resolved; select bodies by bodyNumber."
        ))),
        (None, Some(number), _) if (1..=body_count).contains(&number) => Ok(vec![number]),
        (None, Some(number), _) => Err(invalid(format!(
            "Body number {number} does not exist; revision {revision_id} has bodies 1 to {body_count}."
        ))),
        _ => Err(invalid(
            "A relation target must name exactly one of label or bodyNumber.".into(),
        )),
    }
}

/// Left × right body pairs without self pairs, each unordered pair once in
/// its first orientation.
fn expand(left: &[u32], right: &[u32]) -> Vec<(u32, u32)> {
    let mut seen = HashSet::new();
    let mut pairs = Vec::new();
    for &first in left {
        for &second in right {
            if first != second && seen.insert((first.min(second), first.max(second))) {
                pairs.push((first, second));
            }
        }
    }
    pairs
}

fn describe(target: &BodyRelationTarget) -> String {
    match (&target.label, target.body_number) {
        (Some(label), _) => format!("label {label:?}"),
        (None, Some(number)) => format!("body {number}"),
        (None, None) => "an empty target".into(),
    }
}

fn check_brep_budget(
    request_id: &str,
    sizes: impl IntoIterator<Item = Option<u64>>,
) -> Result<(), MeasurementError> {
    let mut total = 0u64;
    for size in sizes {
        let size = size.ok_or_else(|| {
            relation_error(
                request_id,
                "snapshot_mismatch",
                "Recorded BREP size is missing.",
            )
        })?;
        total = total.saturating_add(size);
    }
    if total > MAX_BREP_BYTES {
        return Err(MeasurementError::invalid_request(
            request_id,
            format!(
                "Relation geometry totals {total} bytes; the BREP limit is {MAX_BREP_BYTES} bytes."
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // test-meta: level=unit; requires=none; purpose=contract
    use super::*;

    #[test]
    fn expansion_skips_self_pairs_and_reports_unordered_duplicates_once() {
        assert_eq!(expand(&[1, 2], &[2, 3]), vec![(1, 2), (1, 3), (2, 3)]);
        assert_eq!(expand(&[1, 2], &[1, 2]), vec![(1, 2)]);
        assert_eq!(expand(&[4], &[1, 2]), vec![(4, 1), (4, 2)]);
        assert!(expand(&[3], &[3]).is_empty());
    }

    #[test]
    fn brep_budget_counts_every_staged_body() {
        let request_id = "a0000000-0000-4000-8000-000000000072";
        assert!(check_brep_budget(request_id, [Some(MAX_BREP_BYTES)]).is_ok());
        let error = check_brep_budget(request_id, [Some(MAX_BREP_BYTES), Some(1)]).unwrap_err();
        assert_eq!(error.kind, "invalid_request");
        assert!(error.message.contains(&MAX_BREP_BYTES.to_string()));
    }
}
