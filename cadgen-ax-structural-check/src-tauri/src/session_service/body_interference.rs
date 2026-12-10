//! Scan every body pair of one revision's exact geometry for interference
//! (ADR-0005). The result feeds the Structural check; no artifact, revision or
//! session state changes.
use super::body_relations::{relation_error, ObservedRevision};
use super::*;
use crate::runtime::body_interference::{
    self as interference, BodyInterferenceScan, InterferenceBodyBrep, InterferenceGeometry,
};
use std::collections::BTreeSet;

/// Total staged BREP bytes one scan may read. Each file is also bound by the
/// per-file exact geometry limit of the job runner.
const MAX_SCAN_BREP_BYTES: u64 = 4 * crate::runtime::cadquery::MAX_EXACT_BYTES;

impl SessionService {
    /// Scans the latest successful CadQuery execution of a revision: its
    /// per-body BREPs when the bodies are labelled, otherwise the solids of
    /// its final exact BREP.
    pub(crate) async fn scan_body_interference(
        &self,
        session_id: &str,
        revision_id: &str,
    ) -> Result<BodyInterferenceScan, MeasurementError> {
        let request_id = uuid();
        let target = ObservedRevision {
            request_id: &request_id,
            session_id,
            revision_id,
        };
        let receipt = self.relation_receipt(target)?;
        let root = self.measurement_job_group.path();
        match receipt.body_labels.as_ref() {
            Some(manifest) => {
                manifest.validate().map_err(|error| {
                    relation_error(
                        &request_id,
                        "snapshot_mismatch",
                        format!("Recorded body label manifest is invalid: {error}"),
                    )
                })?;
                let count = manifest.bodies.len();
                check_body_count(&request_id, count)?;
                let numbers = (1..=count as u32).collect::<BTreeSet<_>>();
                let records = self.relation_body_breps(target, &receipt, manifest, &numbers)?;
                check_brep_budget(
                    &request_id,
                    records.iter().map(|(artifact, _, _)| artifact.bytes),
                )?;
                let mut contents = Vec::with_capacity(records.len());
                for (artifact, number, sha256) in &records {
                    contents.push(self.read_relation_brep(
                        &request_id,
                        artifact,
                        sha256,
                        &format!("Body {number} BREP"),
                    )?);
                }
                let geometry = InterferenceGeometry::BodyBreps(
                    records
                        .iter()
                        .zip(&contents)
                        .map(|((_, number, sha256), bytes)| InterferenceBodyBrep {
                            body_number: *number,
                            label: manifest.bodies[*number as usize - 1].label.as_str(),
                            bytes,
                            sha256,
                        })
                        .collect(),
                );
                Ok(
                    interference::scan(&self.exact_query_runtime, root, &request_id, &geometry)
                        .await?,
                )
            }
            None => {
                let exact = self.relation_exact_brep(target, &receipt)?;
                check_body_count(&request_id, exact.body_count as usize)?;
                check_brep_budget(&request_id, [exact.artifact.bytes])?;
                let bytes = self.read_relation_brep(
                    &request_id,
                    &exact.artifact,
                    &exact.sha256,
                    "Exact BREP",
                )?;
                let geometry = InterferenceGeometry::ExactBrep {
                    bytes: &bytes,
                    sha256: &exact.sha256,
                    body_count: exact.body_count,
                };
                Ok(
                    interference::scan(&self.exact_query_runtime, root, &request_id, &geometry)
                        .await?,
                )
            }
        }
    }
}

/// Rejects a revision whose body count is out of bounds instead of scanning
/// only part of it.
fn check_body_count(request_id: &str, body_count: usize) -> Result<(), MeasurementError> {
    if !(1..=interference::MAX_BODIES).contains(&body_count) {
        return Err(MeasurementError::invalid_request(
            request_id,
            format!(
                "Interference scan covers 1 to {} bodies; the revision has {body_count}.",
                interference::MAX_BODIES
            ),
        ));
    }
    Ok(())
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
    if total > MAX_SCAN_BREP_BYTES {
        return Err(MeasurementError::invalid_request(
            request_id,
            format!(
                "Interference geometry totals {total} bytes; the scan limit is {MAX_SCAN_BREP_BYTES} bytes."
            ),
        ));
    }
    Ok(())
}
