use super::*;

fn origin() -> Origin {
    Origin {
        point: [32, 40],
        patch: vec![],
        rect: [50, 60, 500, 600],
        prior_title: "Untitled".into(),
        goal: "创建两个物体".into(),
        count: 2,
    }
}
fn series() -> Series {
    serde_json::from_value(json!({"first":"Part1","labels":["X","Y"],"before":[0,0],
        "rows":[[-1,3],[2,-4]]}))
    .unwrap()
}
#[test]
fn quantities_are_verified_against_the_whole_utterance() {
    for s in [
        "请创建十个物体，然后导出这十个物体",
        "创建 10 个随机物体",
        "create ten parts",
        "创建10颗珠子",
    ] {
        assert_eq!(quantity(s), Some(10), "{s}");
    }
    assert_eq!(quantity("建两个模型"), Some(2));
    for s in [
        "创建物体",
        "创建十个物体，改成五个",
        "不要创建十个物体",
        "十个还是六个？",
        "创建第十个物体",
        "创建一个物体",
        "创建十二个以上的物体，或者两个",
        "二十个物体",
        "创建3个物体和4个灯",
        "create 100 objects",
        "create two or four objects",
        "create 1.2个图形",
    ] {
        assert_eq!(quantity(s), None, "{s}");
    }
}
#[test]
fn validate_the_entire_series_before_sending_any_input() {
    let title = "Untitled - Part1";
    let p = series().plan(&origin(), title).unwrap();
    assert_eq!(p.groups.len(), 2);
    assert_eq!(p.groups[1].fields[0].value, 2.);
    assert!(series().plan(&origin(), "Untitled - Part1...").is_err());
    assert!(series().plan(&origin(), "Untitled - OtherPart1").is_err());
    for (field, value) in [
        ("rows", json!([[2, 3]])),
        ("rows", json!([[1, 2], [1, 2]])),
        ("rows", json!([[1, 2], [3]])),
        ("rows", json!([[1, 2], [0, 0]])),
        ("labels", json!(["X", "X"])),
        ("labels", json!(["X", "Python"])),
        ("first", json!("Part2")),
        ("before", json!([0])),
    ] {
        let mut request = serde_json::to_value(series()).unwrap();
        request[field] = value;
        let wrong: Series = serde_json::from_value(request).unwrap();
        assert!(wrong.plan(&origin(), title).is_err(), "{field}");
    }
    let mut request = serde_json::to_value(series()).unwrap();
    request["point"] = json!([35, 42]);
    assert!(serde_json::from_value::<Series>(request).is_err());
}
#[test]
fn repeated_clicks_require_the_original_visible_control_and_active_item() {
    let tree = json!({"root":{"truncated":false,"accessibility_available":true,"elements":[
        {"process_id":3,"enabled":true,"is_password":false,"offscreen":false,
        "bounds_coordinate_mismatch":false,"role":"Button","name":"Object","automation_id":"panel.item",
        "invoke_pattern_available":true,"policy_tier":"task_grant","bounds":{"x":67,"y":85,"width":30,"height":30}},
        {"process_id":3,"enabled":true,"is_password":false,"offscreen":false,
        "bounds_coordinate_mismatch":false,"role":"Edit","name":"Part1"}
    ]}});
    assert!(tool(&tree, &origin(), 3, "Part1").is_ok());
    assert!(tool(&tree, &origin(), 4, "Part1").is_err());
    assert!(tool(&tree, &origin(), 3, "Part2").is_err());
    for (field, value) in [
        ("role", json!("Group")),
        ("offscreen", json!(true)),
        ("is_password", json!(true)),
        ("policy_tier", json!("confirm")),
        ("name", json!("Remove item")),
        ("automation_id", json!("")),
        ("bounds", json!({"x":0,"y":0,"width":30,"height":30})),
    ] {
        let mut wrong = tree.clone();
        wrong["root"]["elements"][0][field] = value;
        assert!(tool(&wrong, &origin(), 3, "Part1").is_err(), "{field}");
    }
    let mut duplicate = tree.clone();
    duplicate["root"]["elements"]
        .as_array_mut()
        .unwrap()
        .push(tree["root"]["elements"][0].clone());
    assert!(tool(&duplicate, &origin(), 3, "Part1").is_err());
}
