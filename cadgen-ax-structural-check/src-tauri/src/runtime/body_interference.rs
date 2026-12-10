//! All-pairs body interference scan over staged, hash-verified BREPs
//! (ADR-0005).
//!
//! The worker (`sidecars/cadquery/body_interference.py`) owns candidate
//! selection, the exact overlap and the interference threshold; it reuses the
//! Boolean primitives of `body_relations.py`. This module stages its inputs
//! through the exact query job runner and rejects responses that break the
//! result contract.
use crate::protocol::ExactGeometryQueryError;
use crate::runtime::exact_query::{ExactQueryRuntime, VerifiedInput, WorkerSpec};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

/// The job runner stages `worker` as its entry script and runs Python in
/// isolated mode, so the entry adds the private job directory to the import
/// path before loading the staged modules.
const ENTRY: &str = "import sys\n\
from pathlib import Path\n\
sys.path.insert(0, str(Path.cwd()))\n\
from body_interference import main\n\
raise SystemExit(main())\n";
const WORKER: &str = include_str!("../../sidecars/cadquery/body_interference.py");
const RELATIONS: &str = include_str!("../../sidecars/cadquery/body_relations.py");
/// Overlaps at or below this volume are contact (ADR-0005). Mirrors
/// `INTERFERENCE_VOLUME_MM3` of the worker, which echoes it.
pub(crate) const INTERFERENCE_VOLUME_MM3: f64 = 1.0;
/// Mirrors `MAX_BODIES` of the worker; covers the 1000-body label limit.
pub(crate) const MAX_BODIES: usize = 1024;
/// A large assembly may need many Boolean common operations in one job.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(600);
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CAUSE_BYTES: usize = 2048;
const EXACT_BREP_NAME: &str = "model.brep";

/// Geometry one scan reads.
pub(crate) enum InterferenceGeometry<'a> {
    /// One BREP per labelled body, numbered 1 through the body count.
    BodyBreps(Vec<InterferenceBodyBrep<'a>>),
    /// The final exact BREP; body `n` is its `n`th solid (ADR-0001).
    ExactBrep {
        bytes: &'a [u8],
        sha256: &'a str,
        body_count: u32,
    },
}

pub(crate) struct InterferenceBodyBrep<'a> {
    pub body_number: u32,
    pub label: &'a str,
    pub bytes: &'a [u8],
    pub sha256: &'a str,
}

impl InterferenceGeometry<'_> {
    fn source(&self) -> &'static str {
        match self {
            Self::BodyBreps(_) => "bodyBrep",
            Self::ExactBrep { .. } => "exactBrep",
        }
    }

    fn body_count(&self) -> usize {
        match self {
            Self::BodyBreps(bodies) => bodies.len(),
            Self::ExactBrep { body_count, .. } => *body_count as usize,
        }
    }

    fn label(&self, body_number: u32) -> Option<&str> {
        match self {
            Self::BodyBreps(bodies) => bodies
                .get(body_number.checked_sub(1)? as usize)
                .map(|body| body.label),
            Self::ExactBrep { .. } => None,
        }
    }
}

/// The `bodyInterference` input of the structural-anchor sidecar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BodyInterferenceScan {
    pub threshold_mm3: f64,
    pub body_count: u32,
    pub candidate_pairs: u64,
    pub passed: bool,
    pub interferences: Vec<BodyInterference>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BodyInterference {
    pub left: InterferenceBody,
    pub right: InterferenceBody,
    pub overlap_volume_mm3: f64,
    pub centroid: [f64; 3],
    pub bounds: InterferenceBounds,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InterferenceBody {
    pub body_number: u32,
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InterferenceBounds {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

fn body_brep_name(body_number: u32) -> String {
    format!("bodies/body-{body_number:04}.brep")
}

pub(crate) async fn scan(
    runtime: &ExactQueryRuntime,
    root: &Path,
    request_id: &str,
    geometry: &InterferenceGeometry<'_>,
) -> Result<BodyInterferenceScan, ExactGeometryQueryError> {
    let failure = |kind: &str, message: String| ExactGeometryQueryError {
        request_id: request_id.into(),
        kind: kind.into(),
        message,
    };
    let count = geometry.body_count();
    if !(1..=MAX_BODIES).contains(&count) {
        return Err(failure(
            "invalid_request",
            format!("Interference scan covers 1 to {MAX_BODIES} bodies; the revision has {count}."),
        ));
    }
    let (inputs, request) = match geometry {
        InterferenceGeometry::BodyBreps(bodies) => {
            if bodies
                .iter()
                .enumerate()
                .any(|(index, body)| body.body_number as usize != index + 1)
            {
                return Err(failure(
                    "invalid_request",
                    "Interference bodies must be numbered 1 through the body count.".into(),
                ));
            }
            let names = bodies
                .iter()
                .map(|body| body_brep_name(body.body_number))
                .collect::<Vec<_>>();
            let request = serde_json::to_vec(&serde_json::json!({
                "protocolVersion": 1,
                "requestId": request_id,
                "geometrySource": geometry.source(),
                "exactBrep": null,
                "bodies": bodies.iter().zip(&names).map(|(body, name)| serde_json::json!({
                    "bodyNumber": body.body_number,
                    "label": body.label,
                    "path": name,
                    "sha256": body.sha256,
                })).collect::<Vec<_>>(),
            }));
            let inputs = bodies
                .iter()
                .zip(names)
                .map(|(body, name)| (name, body.bytes, body.sha256))
                .collect::<Vec<_>>();
            (inputs, request)
        }
        InterferenceGeometry::ExactBrep {
            bytes,
            sha256,
            body_count,
        } => (
            vec![(EXACT_BREP_NAME.to_string(), *bytes, *sha256)],
            serde_json::to_vec(&serde_json::json!({
                "protocolVersion": 1,
                "requestId": request_id,
                "geometrySource": geometry.source(),
                "exactBrep": {"path": EXACT_BREP_NAME, "sha256": sha256, "bodyCount": body_count},
                "bodies": [],
            })),
        ),
    };
    let request = request.map_err(|_| {
        failure(
            "invalid_request",
            "Body interference request cannot be encoded.".into(),
        )
    })?;
    let verified = inputs
        .iter()
        .map(|(name, bytes, sha256)| VerifiedInput {
            name,
            bytes,
            sha256,
        })
        .collect::<Vec<_>>();
    let response = runtime
        .execute_verified_worker(
            root,
            request_id,
            &verified,
            WorkerSpec {
                worker: ENTRY.into(),
                files: vec![
                    ("body_interference.py".into(), WORKER.as_bytes().to_vec()),
                    ("body_relations.py".into(), RELATIONS.as_bytes().to_vec()),
                ],
                request,
                response_limit: MAX_RESPONSE_BYTES,
            },
            TIMEOUT,
        )
        .await?;
    validate_response(&response.bytes, response.exited_ok, request_id, geometry)
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum NativeResponse {
    #[serde(rename_all = "camelCase")]
    Success {
        protocol_version: u32,
        request_id: String,
        geometry_source: String,
        scan: BodyInterferenceScan,
    },
    #[serde(rename_all = "camelCase")]
    Error {
        protocol_version: u32,
        request_id: String,
        error: NativeError,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeError {
    kind: String,
    message: String,
}

fn validate_response(
    bytes: &[u8],
    exited_ok: bool,
    request_id: &str,
    geometry: &InterferenceGeometry<'_>,
) -> Result<BodyInterferenceScan, ExactGeometryQueryError> {
    let failure = |kind: &str, message: String| ExactGeometryQueryError {
        request_id: request_id.into(),
        kind: kind.into(),
        message,
    };
    let invalid = || {
        failure(
            "invalid_output",
            "Body interference worker response conflicts with the requested scan.".into(),
        )
    };
    let response: NativeResponse = serde_json::from_slice(bytes).map_err(|_| {
        failure(
            "invalid_output",
            "Body interference worker returned an invalid response contract.".into(),
        )
    })?;
    match response {
        NativeResponse::Success {
            protocol_version,
            request_id: echoed,
            geometry_source,
            scan,
        } => {
            if !exited_ok
                || protocol_version != 1
                || echoed != request_id
                || geometry_source != geometry.source()
                || !valid_scan(&scan, geometry)
            {
                return Err(invalid());
            }
            Ok(scan)
        }
        NativeResponse::Error {
            protocol_version,
            request_id: echoed,
            error,
        } => {
            if exited_ok
                || protocol_version != 1
                || echoed != request_id
                || !["invalid_request", "hash_mismatch", "query_failed"]
                    .contains(&error.kind.as_str())
                || error.message.is_empty()
                || error.message.len() > MAX_CAUSE_BYTES
            {
                return Err(invalid());
            }
            Err(failure(&error.kind, error.message))
        }
    }
}

/// Checks the invariants that tie the scan to its request, without
/// re-deriving the worker's geometry.
fn valid_scan(scan: &BodyInterferenceScan, geometry: &InterferenceGeometry<'_>) -> bool {
    let count = geometry.body_count() as u64;
    let finite = |values: &[f64; 3]| values.iter().all(|value| value.is_finite());
    let body = |body: &InterferenceBody| {
        (1..=count).contains(&u64::from(body.body_number))
            && body.label.as_deref() == geometry.label(body.body_number)
    };
    let mut previous = None;
    for found in &scan.interferences {
        let pair = (found.left.body_number, found.right.body_number);
        if pair.0 >= pair.1
            || previous.is_some_and(|previous| previous >= pair)
            || !body(&found.left)
            || !body(&found.right)
            || !found.overlap_volume_mm3.is_finite()
            || found.overlap_volume_mm3 <= INTERFERENCE_VOLUME_MM3
            || !finite(&found.centroid)
            || !finite(&found.bounds.min)
            || !finite(&found.bounds.max)
            || (0..3).any(|axis| found.bounds.min[axis] > found.bounds.max[axis])
        {
            return false;
        }
        previous = Some(pair);
    }
    scan.threshold_mm3 == INTERFERENCE_VOLUME_MM3
        && u64::from(scan.body_count) == count
        && scan.candidate_pairs <= count * count.saturating_sub(1) / 2
        && scan.candidate_pairs >= scan.interferences.len() as u64
        && scan.passed == scan.interferences.is_empty()
}

#[cfg(test)]
mod tests {
    // test-meta: level=unit; requires=none; purpose=contract
    use super::*;
    use serde_json::json;

    const REQUEST_ID: &str = "a0000000-0000-4000-8000-000000000145";
    const SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    fn labelled() -> InterferenceGeometry<'static> {
        InterferenceGeometry::BodyBreps(
            ["base.deck", "pump.motor"]
                .into_iter()
                .enumerate()
                .map(|(index, label)| InterferenceBodyBrep {
                    body_number: index as u32 + 1,
                    label,
                    bytes: b"",
                    sha256: SHA,
                })
                .collect(),
        )
    }

    fn found() -> serde_json::Value {
        json!({
            "left": {"bodyNumber": 1, "label": "base.deck"},
            "right": {"bodyNumber": 2, "label": "pump.motor"},
            "overlapVolumeMm3": 200.0,
            "centroid": [9.0, 5.0, 5.0],
            "bounds": {"min": [8.0, 0.0, 0.0], "max": [10.0, 10.0, 10.0]}
        })
    }

    fn response(scan: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "protocolVersion": 1, "requestId": REQUEST_ID, "status": "success",
            "geometrySource": "bodyBrep", "scan": scan,
        }))
        .unwrap()
    }

    fn scan_with(interferences: serde_json::Value, passed: bool) -> serde_json::Value {
        json!({"thresholdMm3": 1.0, "bodyCount": 2, "candidatePairs": 1,
               "passed": passed, "interferences": interferences})
    }

    #[test]
    fn accepts_a_consistent_scan() {
        let scan = validate_response(
            &response(scan_with(json!([found()]), false)),
            true,
            REQUEST_ID,
            &labelled(),
        )
        .unwrap();
        assert_eq!(scan.interferences[0].left.label.as_deref(), Some("base.deck"));
        assert_eq!(scan.interferences[0].overlap_volume_mm3, 200.0);
    }

    #[test]
    fn rejects_scans_that_break_the_contract() {
        let mut swapped = found();
        swapped["left"] = json!({"bodyNumber": 2, "label": "pump.motor"});
        swapped["right"] = json!({"bodyNumber": 1, "label": "base.deck"});
        let mut relabelled = found();
        relabelled["left"]["label"] = json!("other");
        let mut small = found();
        small["overlapVolumeMm3"] = json!(1.0);
        let mut inverted = found();
        inverted["bounds"]["min"] = json!([11.0, 0.0, 0.0]);
        for scan in [
            // A failing interference reported as passed.
            scan_with(json!([found()]), true),
            // Passing without interferences is required to report passed.
            scan_with(json!([]), false),
            scan_with(json!([swapped]), false),
            scan_with(json!([relabelled]), false),
            scan_with(json!([small]), false),
            scan_with(json!([inverted]), false),
            scan_with(json!([found(), found()]), false),
            json!({"thresholdMm3": 2.0, "bodyCount": 2, "candidatePairs": 0,
                   "passed": true, "interferences": []}),
            json!({"thresholdMm3": 1.0, "bodyCount": 3, "candidatePairs": 0,
                   "passed": true, "interferences": []}),
            json!({"thresholdMm3": 1.0, "bodyCount": 2, "candidatePairs": 2,
                   "passed": true, "interferences": []}),
        ] {
            assert_eq!(
                validate_response(&response(scan.clone()), true, REQUEST_ID, &labelled())
                    .unwrap_err()
                    .kind,
                "invalid_output",
                "{scan}"
            );
        }
        assert_eq!(
            validate_response(
                &response(scan_with(json!([]), true)),
                false,
                REQUEST_ID,
                &labelled()
            )
            .unwrap_err()
            .kind,
            "invalid_output"
        );
    }

    #[test]
    fn worker_errors_keep_their_kind_only_when_known() {
        let error = |kind: &str, exited_ok: bool| {
            validate_response(
                &serde_json::to_vec(&json!({"protocolVersion": 1, "requestId": REQUEST_ID,
                    "status": "error", "error": {"kind": kind, "message": "Boolean failed."}}))
                .unwrap(),
                exited_ok,
                REQUEST_ID,
                &labelled(),
            )
            .unwrap_err()
            .kind
        };
        assert_eq!(error("query_failed", false), "query_failed");
        assert_eq!(error("invented", false), "invalid_output");
        assert_eq!(error("query_failed", true), "invalid_output");
    }
}
