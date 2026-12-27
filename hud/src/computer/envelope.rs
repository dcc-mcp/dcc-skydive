//! Local action-envelope correlation for the remote proposal and CUA receipt.
//! The envelope deliberately contains metadata only. It never copies field
//! values, screenshots or credentials into the UI event stream.
use crate::{
    Emit,
    cua::{Target, VERSION},
    timing,
};
use serde_json::{Value, json};

fn action_kind(action: &Value) -> (&str, &str) {
    (
        action["action"].as_str().unwrap_or("unknown"),
        action["input_kind"].as_str().unwrap_or("unknown"),
    )
}

pub(crate) fn dispatch(
    emit: &Emit,
    target: &Target,
    observation: &Value,
    action: &Value,
    parent_id: Option<&str>,
) -> String {
    let id = format!("env_{}", uuid::Uuid::new_v4().simple());
    let (kind, input_kind) = action_kind(action);
    timing::mark("action_envelope_created");
    let mut event = json!({
        "op":"computer_envelope",
        "phase":"dispatch",
        "id":id,
        "provider":"dcc-cua",
        "runtime":VERSION,
        "pid":target.pid,
        "hwnd":target.window_id,
        "observation_id":observation["observation_id"],
        "action":kind,
        "input_kind":input_kind
    });
    if let Some(parent_id) = parent_id.filter(|id| !id.is_empty()) {
        event["parent_id"] = json!(parent_id);
    }
    emit(event);
    id
}

pub(crate) fn receipt(emit: &Emit, id: &str, receipt: &Value) {
    timing::mark("action_envelope_receipt");
    emit(json!({
        "op":"computer_envelope",
        "phase":"receipt",
        "id":id,
        "success":receipt["success"],
        "status":receipt["status"]
    }));
}

pub(crate) fn terminal(emit: &Emit, id: &str, verified: bool) {
    timing::mark("action_envelope_terminal");
    emit(json!({
        "op":"computer_envelope",
        "phase":"terminal",
        "id":id,
        "verified":verified
    }));
}
