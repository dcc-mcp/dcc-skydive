use super::*;

#[test]
fn task_methods_are_platform_specific_and_do_not_leak_to_read_only_scopes() {
    for (os, activate, live) in [
        (Native::Windows, true, true),
        (Native::Mac, false, false),
        (Native::X11, false, true),
    ] {
        let methods = os.methods(Scope::Computer);
        assert!(methods.contains(&"get_window_state") && methods.contains(&"snapshot"));
        assert!(!methods.contains(&"accessibility_snapshot"));
        assert_eq!(methods.contains(&"change_window_state"), activate);
        for name in [
            "live_observation_start",
            "live_observation_state",
            "live_observation_stop",
        ] {
            assert_eq!(methods.contains(&name), live);
            assert!(!os.methods(Scope::Pointer).contains(&name));
        }
        assert_eq!(
            os.methods(Scope::Guide),
            ["get_window_state", "accessibility_snapshot"]
        );
        assert_eq!(os.methods(Scope::Document), ["get_window_state"]);
    }
}

#[test]
fn the_same_keys_have_one_driver_spelling_and_never_fallback_to_system_keys() {
    let encode = |os: Native, keys: &str| {
        os.wire_chord(&keys.split('+').map(str::to_owned).collect::<Vec<_>>())
    };
    assert_eq!(
        encode(Native::Mac, "Cmd+Shift+Period").unwrap(),
        "Cmd+Shift+."
    );
    assert_eq!(encode(Native::X11, "Ctrl+Minus").unwrap(), "Ctrl+-");
    assert_eq!(
        encode(Native::Mac, "Cmd+Shift+F12").unwrap(),
        "Cmd+Shift+F12"
    );
    assert!(encode(Native::Mac, "F13").is_err());
    assert!(encode(Native::X11, "F24").is_ok());
    assert!(encode(Native::X11, "Cmd+A").is_err());
    for os in [Native::Mac, Native::X11] {
        for keys in [
            "Win+P",
            "Shift+Shift+1",
            "LCtrl+K",
            "F25",
            "Insert",
            "NumpadEnter",
            "Escape",
            "X+Y",
        ] {
            assert!(encode(os, keys).is_err(), "{os:?} {keys}");
        }
        assert!(
            os.validate_raw(&json!({"action":"drag","button":"left"}))
                .is_ok()
        );
        for bad in [
            json!({"action":"drag","button":"middle"}),
            json!({"action":"click","modifiers":["Ctrl"]}),
            json!({"action":"type"}),
            json!({"action":"scroll"}),
        ] {
            assert!(os.validate_raw(&bad).is_err());
        }
    }
}

#[test]
fn a_different_binary_or_a_desktop_wide_fallback_fails_package_checks() {
    for (platform, os, availability, arch) in [
        (Native::Windows, "windows", "windows", "x86_64"),
        (
            Native::X11,
            "linux",
            "linux_local_x11_non_composited",
            "x86_64",
        ),
        (
            Native::Mac,
            "macos",
            "macos_on_screen_application_window",
            "aarch64",
        ),
        (
            Native::Mac,
            "macos",
            "macos_on_screen_application_window",
            "x86_64",
        ),
    ] {
        let mut manifest = json!({"name":"dcc-cua","version":VERSION,"target":{"os":os,"arch":arch},
            "runtime":{"exact_window_pixels":{"availability":availability,"whole_desktop_fallback":false,
            "required_selectors":["--pid","--window-id"],"input_available":true,"input_actions":BASIC,
            "activation_available":false,"activation_scope":"same_exact_pid_hwnd_session","wayland_supported":false,
            "key_sequence":{"capability":"guarded_key_sequence_v1","action_scope":"raw_input/key_sequence",
            "delivery_mode":"foreground","requires_visible_execution_frame":true,"max_steps":64}}}});
        if platform == Native::Windows {
            assert!(platform.validate(&manifest, arch).is_err());
            manifest["runtime"]["keyboard"] = json!({
                "schema":"dcc-cua/windows-keyboard/v1", "scope":"foreground_exact_window",
                "sequence_max_modifiers":4, "keys":[{"name":"F24"}]
            });
            let mut wrong_scope = manifest.clone();
            wrong_scope["runtime"]["keyboard"]["scope"] = json!("global");
            assert!(platform.validate(&wrong_scope, arch).is_err());
        }
        platform.validate(&manifest, arch).unwrap();
        assert!(platform.validate(&manifest, "unknown").is_err());
        for (path, value) in [
            ("/version", json!("wrong")),
            ("/target/os", json!("other")),
            (
                "/runtime/exact_window_pixels/whole_desktop_fallback",
                json!(true),
            ),
            (
                "/runtime/exact_window_pixels/required_selectors",
                json!(["--pid"]),
            ),
            (
                "/runtime/exact_window_pixels/key_sequence/delivery_mode",
                json!("background"),
            ),
            (
                "/runtime/exact_window_pixels/key_sequence/requires_visible_execution_frame",
                json!(false),
            ),
        ] {
            let mut bad = manifest.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(platform.validate(&bad, arch).is_err(), "{path}");
        }
    }
}
