// test-meta: level=integration; requires=filesystem,sqlite,subprocess,cadquery; purpose=contract,regression
//! ADR-0005 (#145): the Structural check scans every body pair of a revision's
//! exact geometry for interference. Face contact passes; an overlap above
//! 1 mm^3 is reported with both body labels. The result is the
//! `bodyInterference` input of the structural-anchor sidecar.
//! Regression source: session c1b87436, where touching separate solids were
//! rejected by the merged-STL topology check. All geometry is synthetic.
use super::*;
use crate::protocol::{RenderCadqueryRevisionInput, UpdateModelSourceInput};

const HEADER: &str = "import cadquery as cq\n";

/// deck (body 1) and frame (body 2) share a face; pin (body 3) overlaps deck
/// by 2 x 10 x 10 = 200 mm^3.
const OVERLAPPING: &str = "deck = cq.Workplane('XY').box(10, 10, 10)\n\
frame = cq.Workplane('XY').box(10, 10, 10).translate((0, 10, 0))\n\
pin = cq.Workplane('XY').box(10, 10, 10).translate((8, 0, 0))\n\
bodies = {'base.deck': deck, 'base.frame': frame, 'pump.pin': pin}\n";

/// Only face contact between the two bodies.
const TOUCHING: &str = "deck = cq.Workplane('XY').box(10, 10, 10)\n\
frame = cq.Workplane('XY').box(10, 10, 10).translate((0, 10, 0))\n\
bodies = {'base.deck': deck, 'base.frame': frame}\n";

/// Two separate solids without labels: 3.5 mm apart.
const UNLABELED: &str = "result = cq.Workplane('XY').box(10, 10, 10).union(cq.Workplane('XY').box(10, 10, 10).translate((13.5, 0, 0)), clean=False)\n";

struct Revision {
    directory: PathBuf,
    service: SessionService,
    session_id: String,
    revision_id: String,
}

impl Drop for Revision {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn revision(name: &str, body: &str) -> Revision {
    let directory = temp_app_data_dir(name);
    let service = sqlite_service(&directory);
    let session_id = service
        .create_session(CreateCadSessionInput::default())
        .unwrap()
        .session_id;
    let revision_id = service
        .update_model_source(UpdateModelSourceInput {
            session_id: session_id.clone(),
            source_language: CadSourceLanguage::Cadquery,
            source: format!("{HEADER}{body}"),
            parent_revision_id: None,
            parameters: None,
        })
        .unwrap()
        .revision_id;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let execution = runtime
        .block_on(service.render_cadquery_revision(RenderCadqueryRevisionInput {
            session_id: session_id.clone(),
            revision_id: revision_id.clone(),
        }))
        .unwrap();
    assert_eq!(
        execution.receipt.status,
        CadqueryExecutionStatus::Succeeded,
        "{:?}",
        execution.receipt
    );
    Revision {
        directory,
        service,
        session_id,
        revision_id,
    }
}

fn scan(revision: &Revision) -> Value {
    crate::cli::structural::observe_body_interference(
        &revision.service,
        &revision.directory,
        &revision.session_id,
        &revision.revision_id,
    )
    .unwrap()
}

// test-meta: level=integration; requires=filesystem,sqlite,subprocess,cadquery; purpose=contract,regression
#[test]
fn face_contact_between_labelled_bodies_passes() {
    let revision = revision("structural-touching", TOUCHING);
    let result = scan(&revision);
    assert_eq!(result["passed"], true, "{result}");
    assert_eq!(result["bodyCount"], 2, "{result}");
    assert_eq!(result["thresholdMm3"], 1.0, "{result}");
    assert_eq!(result["interferences"], json!([]), "{result}");
}

// test-meta: level=integration; requires=filesystem,sqlite,subprocess,cadquery; purpose=contract
#[test]
fn overlapping_bodies_are_reported_with_labels_and_volume() {
    let revision = revision("structural-overlap", OVERLAPPING);
    let result = scan(&revision);
    assert_eq!(result["passed"], false, "{result}");
    assert_eq!(result["bodyCount"], 3, "{result}");
    let found = result["interferences"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{result}");
    assert_eq!(found[0]["left"], json!({"bodyNumber": 1, "label": "base.deck"}));
    assert_eq!(found[0]["right"], json!({"bodyNumber": 3, "label": "pump.pin"}));
    let volume = found[0]["overlapVolumeMm3"].as_f64().unwrap();
    assert!((volume - 200.0).abs() < 1e-6, "{volume}");
    assert_eq!(found[0]["centroid"].as_array().unwrap().len(), 3);
}

// test-meta: level=integration; requires=filesystem,sqlite,subprocess,cadquery; purpose=contract
#[test]
fn unlabeled_revision_scans_the_exact_model_solids() {
    let revision = revision("structural-unlabeled", UNLABELED);
    let result = scan(&revision);
    assert_eq!(result["passed"], true, "{result}");
    assert_eq!(result["bodyCount"], 2, "{result}");
}

// test-meta: level=integration; requires=filesystem,sqlite,subprocess,cadquery; purpose=contract
#[test]
fn unknown_revision_fails_instead_of_passing() {
    let revision = revision("structural-unknown", TOUCHING);
    let error = crate::cli::structural::observe_body_interference(
        &revision.service,
        &revision.directory,
        &revision.session_id,
        "no-such-revision",
    )
    .unwrap_err();
    assert!(!error.message.is_empty());
}
