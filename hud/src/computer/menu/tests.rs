use super::*;

fn window(id: u64) -> Target {
    serde_json::from_value(json!({"pid":42,"window_id":id,"app_name":"Studio.exe","class_name":"QtWindow","title":"New scene"})).unwrap()
}

fn state() -> Value {
    json!({"process_id":42,"window_handle":11,"foreground":true,"exists":true,
        "native_instance":{"process_creation_time_100ns":1234,"window_thread_id":20},
        "native_capture_popup_inventory":{"root_window_handle":11,"capture_window_handle":12,
            "process_id":42,"complete":true,"refusal_reason":null,"authorizes_input":false,
            "candidates":[{"window_handle":12,"process_id":42,"visible":true,"minimized":false,
                "instance":{"owner_window_handle":0,"process_creation_time_100ns":1234,
                    "window_thread_id":20,"window_class_hash":99},"visible_bounds":[100,200,150,240]}]}})
}

fn tree() -> Value {
    json!({"target":{"process_id":42,"window_handle":12},"observation_id":"observation",
        "accessibility_state_id":"state","root":{"accessibility_available":true,"truncated":false,
        "elements":[{"role":"MenuItem","name":"导出当前选择...","process_id":42,"enabled":true,
            "offscreen":false,"is_password":false,"policy_tier":"task_grant","invoke_pattern_available":true,
            "bounds_coordinate_mismatch":false,"element_identity":"identity","element_token":"token",
            "bounds":{"x":101,"y":250,"width":148,"height":20}}]}})
}

#[test]
fn popup_metadata_cannot_grant_input_or_change_the_target() {
    let editor = window(11);
    assert_eq!(capture(&state(), &editor).unwrap().unwrap().hwnd, 12);
    assert_eq!(capture(&json!({}), &editor).unwrap(), None);
    assert!(capture(&state(), &window(9)).is_err());
    for (path, value) in [
        ("/foreground", json!(false)),
        ("/process_id", json!(8)),
        ("/native_capture_popup_inventory/process_id", json!(8)),
        (
            "/native_capture_popup_inventory/root_window_handle",
            json!(9),
        ),
        (
            "/native_capture_popup_inventory/authorizes_input",
            json!(true),
        ),
        (
            "/native_capture_popup_inventory/refusal_reason",
            json!("unavailable"),
        ),
        ("/native_capture_popup_inventory/complete", json!(false)),
        (
            "/native_capture_popup_inventory/candidates/0/process_id",
            json!(8),
        ),
        (
            "/native_capture_popup_inventory/candidates/0/minimized",
            json!(true),
        ),
        (
            "/native_capture_popup_inventory/candidates/0/instance/owner_window_handle",
            json!(10),
        ),
        (
            "/native_capture_popup_inventory/candidates/0/instance/window_thread_id",
            json!(21),
        ),
        (
            "/native_capture_popup_inventory/candidates/0/instance/process_creation_time_100ns",
            json!(1235),
        ),
    ] {
        let mut s = state();
        *s.pointer_mut(path).unwrap() = value;
        assert!(capture(&s, &editor).is_err(), "{path}");
    }
    let mut s = state();
    let rows = s["native_capture_popup_inventory"]["candidates"]
        .as_array_mut()
        .unwrap();
    rows.push(rows[0].clone());
    assert!(capture(&s, &editor).is_err());
}

#[test]
fn export_has_one_visible_semantic_click_and_no_generic_grant() {
    assert_eq!(
        Scope::Menu.actions(),
        json!([{"action":"click","input_kind":"semantic",
        "authorization_category":"task_grant","secret_input":false}])
    );
    let proof = capture(&state(), &window(11)).unwrap().unwrap();
    let menu = window(12);
    assert!(selector(&tree(), &menu, &proof).is_ok());
    assert!(selected_export("&Export Selection…"));
    assert!(!selected_export("Export All..."));
    assert!(!selected_export("导出全部..."));
    for (field, value) in [
        ("name", json!("导出全部...")),
        ("role", json!("Button")),
        ("offscreen", json!(true)),
        ("process_id", json!(41)),
        ("enabled", json!(false)),
        ("policy_tier", json!("review")),
        ("invoke_pattern_available", json!(false)),
        ("element_token", json!("")),
        ("bounds_coordinate_mismatch", json!(true)),
        ("is_password", json!(true)),
        ("bounds", json!({"x":101,"y":250,"width":152,"height":20})),
    ] {
        let mut s = tree();
        s["root"]["elements"][0][field] = value;
        assert!(selector(&s, &menu, &proof).is_err(), "{field}");
    }
    let mut s = tree();
    let rows = s["root"]["elements"].as_array_mut().unwrap();
    rows.push(rows[0].clone());
    assert!(selector(&s, &menu, &proof).is_err());
    assert!(parse::<Choice>(r#"{"selected_export":true,"path":"elsewhere"}"#).is_err());
}

#[test]
fn a_menu_receipt_never_substitutes_for_a_new_owned_export_dialog() {
    let editor = window(11);
    let menu = window(12);
    let before = [editor.clone(), menu.clone()];
    let dialog = Target {
        title: "Export Selection".into(),
        owner_window_id: Some(11),
        is_foreground: true,
        ..window(13)
    };
    let check = |windows: &[Target]| dialog_appeared(&editor, 12, &before, windows);
    assert!(check(std::slice::from_ref(&dialog)));
    assert!(!check(&[menu, dialog.clone()]));
    assert!(!check(&[
        dialog.clone(),
        Target {
            window_id: 14,
            ..dialog.clone()
        }
    ]));
    for other in [
        Target {
            pid: 81,
            ..dialog.clone()
        },
        Target {
            window_id: 11,
            ..dialog.clone()
        },
        Target {
            owner_window_id: None,
            ..dialog.clone()
        },
        Target {
            owner_window_id: Some(10),
            ..dialog.clone()
        },
        Target {
            minimized: true,
            ..dialog.clone()
        },
        Target {
            is_foreground: false,
            ..dialog.clone()
        },
        Target {
            title: "Save".into(),
            ..dialog.clone()
        },
    ] {
        assert!(!check(&[other]));
    }
}
