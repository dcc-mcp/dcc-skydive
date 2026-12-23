use super::*;

const RECT: [i32; 4] = [-700, 40, 640, 440];

#[test]
fn skip_a_matching_middle_field_without_replacing_it() {
    let mut field = pair().fields.remove(0);
    assert_eq!(field.keys(true).len(), 2);
    assert_eq!(field.keys(true)[0]["action"], "type");
    assert!(
        !field
            .keys(true)
            .iter()
            .any(|v| v["action"] == "keyboard_shortcut")
    );
    field.value = field.before;
    assert_eq!(
        field.keys(true),
        vec![json!({"action":"keypress","keys":["Tab"]})]
    );
    assert!(field.keys(false).is_empty());
}

fn pair() -> Fields {
    Fields {
        fields: vec![
            Number {
                label: "宽度".into(),
                before: 0.,
                value: 2.,
            },
            Number {
                label: "高度".into(),
                before: 0.,
                value: -1.8,
            },
        ],
    }
}

fn state(x: &str, y: &str, focus: usize) -> Value {
    let cell = |name: &str, index: usize, value: &str| {
        json!({
           "role":"Edit","process_id":9,"enabled":true,"is_password":false,"name":name,
           "offscreen":false,"policy_tier":"task_grant","bounds_coordinate_mismatch":false,
           "value_pattern_available":true,"value":value,"element_identity":format!("control-{index}"),
           "bounds":{"x":-400,"y":140+index*24,"width":64,"height":20},"focused":focus==index
        })
    };
    json!({"root":{"accessibility_available":true,"elements":[cell("宽度",0,x),cell("高度",1,y)]}})
}

#[test]
fn adjacent_edits_use_physical_coordinates_and_an_exact_focus() {
    let f = pair();
    f.validate().unwrap();
    let start = f
        .inspect(&state("0 ", "0.0", 0), 9, RECT, 0, Some(0))
        .unwrap();
    assert_eq!(start[0].point, [332, 110]);
    let next = f
        .inspect(&state("2.00", "0 ", 1), 9, RECT, 1, Some(1))
        .unwrap();
    assert_eq!(next, start);
    assert!(f.inspect(&state("2 ", "-1.8", 1), 9, RECT, 2, None).is_ok());
    assert!(f.inspect(&state("2", "0", 0), 9, RECT, 1, Some(1)).is_err());
    assert!(f.inspect(&state("2", "0", 1), 10, RECT, 1, None).is_err());
    assert!(
        f.inspect(&state("2", "0", 1), 9, [0, 40, 640, 440], 1, None)
            .is_err()
    );
}

#[test]
fn sibling_overwrite_or_replaced_field_is_detected() {
    let f = pair();
    assert!(
        f.inspect(&state("-1.8", "-1.8", 1), 9, RECT, 2, None)
            .is_err()
    );
    assert!(f.inspect(&state("2", "-1.8", 1), 9, RECT, 1, None).is_err());
    let a = f.inspect(&state("0", "0", 0), 9, RECT, 0, None).unwrap();
    let mut tree = state("2", "-1.8", 1);
    tree["root"]["elements"][0]["element_identity"] = json!("other");
    assert_ne!(f.inspect(&tree, 9, RECT, 2, None).unwrap(), a);
    for (key, v) in [
        ("is_password", json!(true)),
        ("bounds_coordinate_mismatch", json!(true)),
        ("offscreen", json!(true)),
        ("policy_tier", json!("review")),
        ("role", json!("Button")),
        ("value", json!("2mm")),
    ] {
        let mut bad = tree.clone();
        bad["root"]["elements"][0][key] = v;
        assert!(f.inspect(&bad, 9, RECT, 2, None).is_err(), "{key}");
    }
}

#[test]
fn plan_cannot_supply_keys_paths_or_code() {
    for label in [
        "宽度",
        "密码",
        "MEL",
        "脚本区",
        "终端",
        "cmd.exe",
        "授权",
        "是否打开?",
    ] {
        let mut f = pair();
        f.fields[1].label = label.into();
        assert!(f.validate().is_err());
    }
    for n in [1e10, f64::INFINITY, f64::NAN, 0.0000001] {
        let mut f = pair();
        f.fields[0].value = n;
        assert!(f.validate().is_err());
    }
    assert!(serde_json::from_value::<Fields>(json!({"fields":[],"keys":["Enter"]})).is_err());
    assert!(
        serde_json::from_value::<Fields>(
            json!({"fields":[{"label":"宽度","before":0,"value":"2;doSomething()"}]})
        )
        .is_err()
    );
}
