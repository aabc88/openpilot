use super::*;

fn open(root: &Path) -> WebSettings {
    let catalog = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../../openpilot/selfdrive/ssikssik/web/src/features/drive/core/content_catalog.json",
    );
    WebSettings::new(&root.join("web_settings.json"), &catalog)
}

#[test]
fn each_python_setting_survives_partial_updates_and_reopening() {
    // Raw input and normalized JSON from the Python handler. Values that look
    // numeric still round-trip as strings for ratios, volume and support times.
    use Value::{Bool, Float, Integer};
    let text = Value::text;
    let cases = [
        ("auto_update_git_pull", Bool(true), Bool(true)),
        ("auto_update_reboot", text(" PARK "), text("park")),
        ("start_page", text("TOOLS"), text("tools")),
        ("mini_hud_enabled", Integer(1.into()), Bool(true)),
        ("web_sound_enabled", text(" YES "), Bool(true)),
        ("web_sound_volume", Float(0.327), text("0.33")),
        ("web_language", text(" Main_zh-CHT "), text("zh")),
        ("web_lab_enabled", Bool(true), Bool(true)),
        ("vision_fullscreen_default", text("on"), Bool(true)),
        ("carrot_navi_fullscreen_on_tap", Bool(true), Bool(true)),
        ("vision_ar_enabled", Bool(true), Bool(true)),
        ("vision_ar_debug", Bool(true), Bool(true)),
        ("vision_display_mode", text("fit"), text("fit")),
        ("replay_hud_visible", Bool(true), Bool(true)),
        ("replay_insights_tab", text("graphs"), text("graphs")),
        ("carrot_navi_horizontal_mode", text("split"), text("split")),
        (
            "carrot_navi_horizontal_area_1",
            text(" DRIVE_INSIGHTS "),
            text("drive_insights"),
        ),
        (
            "carrot_navi_horizontal_area_2",
            text("traverse_live"),
            text("traverse_live"),
        ),
        ("carrot_navi_split_ratio", Float(0.326), text("0.35")),
        ("carrot_navi_vertical_mode", text("area_2"), text("area_2")),
        (
            "carrot_navi_vertical_area_1",
            text("traverse_live"),
            text("traverse_live"),
        ),
        (
            "carrot_navi_vertical_area_2",
            text("drive_insights"),
            text("drive_insights"),
        ),
        (
            "carrot_navi_vertical_split_ratio",
            Integer(1.into()),
            text("0.70"),
        ),
        ("kmap_enabled", Bool(true), Bool(true)),
        (
            "kmap_url",
            text(" https://example.invalid/map "),
            text("https://example.invalid/map"),
        ),
        ("kmap_overlay_heading_up", Bool(true), Bool(true)),
        ("kmap_overlay_curvature_color", Bool(true), Bool(true)),
        ("kmap_map_type", text("HYBRID"), text("hybrid")),
        (
            "web_upload_url",
            text("https://other.invalid"),
            text(crate::nas::BASE),
        ),
        (
            "support_permission_mode",
            text(" APPROVE_EACH "),
            text("approve_each"),
        ),
        ("support_ttl_seconds", Integer(900.into()), text("900")),
        (
            "support_command_timeout_seconds",
            Integer(15.into()),
            text("15"),
        ),
    ];
    let root = tempfile::tempdir().unwrap();
    let mut expected = defaults();
    assert_eq!(cases.len(), schema::FIELDS.len());
    assert_eq!(open(root.path()).read().unwrap(), expected);
    for ((key, input, output), field) in cases.into_iter().zip(schema::FIELDS) {
        assert_eq!(field.key, key);
        let updates = Value::object([(key, input)]);
        set(&mut expected, key, output).unwrap();
        assert_eq!(
            open(root.path()).update(&updates).unwrap(),
            expected,
            "{key}"
        );
        assert_eq!(open(root.path()).read().unwrap(), expected, "{key}");
    }
    let settings = open(root.path());
    let unknown = Value::object([("unknown_setting", Value::Bool(true))]);
    assert_eq!(settings.update(&unknown).unwrap(), expected);
    let nulls = Value::Object(
        schema::FIELDS
            .iter()
            .map(|field| (field.key.chars().map(u32::from).collect(), Value::Null))
            .collect(),
    );
    assert_eq!(settings.update(&nulls).unwrap(), defaults());
}

#[test]
fn legacy_layout_corrupt_files_and_singleton_pairs_follow_python_fallbacks() {
    let root = tempfile::tempdir().unwrap();
    let settings = open(root.path());
    for data in ["{", "[]", "null"] {
        fs::write(&settings.settings_path, data).unwrap();
        assert_eq!(settings.read().unwrap(), defaults());
    }
    fs::write(&settings.settings_path, r#"{"web_language":"ko"}"#).unwrap();
    for orientation in ["horizontal", "vertical"] {
        let key = format!("carrot_navi_{orientation}_mode");
        assert!(settings.read().unwrap().get(&key).text_eq("split"));
        let first = format!("carrot_navi_{orientation}_area_1");
        let second = format!("carrot_navi_{orientation}_area_2");
        let duplicate = Value::object([
            (first.as_str(), Value::text("navigation")),
            (second.as_str(), Value::text("navigation")),
        ]);
        let saved = settings.update(&duplicate).unwrap();
        assert!(saved.get(&first).text_eq("navigation"));
        assert!(saved.get(&second).text_eq("vision"));
        assert!(saved.get("web_language").text_eq("ko"));
    }
}

#[test]
fn web_lab_gates_only_ar_and_resets_its_preferences_on_capability_changes() {
    let root = tempfile::tempdir().unwrap();
    let settings = open(root.path());
    let Value::Array(spec) = settings.client_spec() else {
        panic!("expected a schema")
    };
    assert_eq!(spec.len(), 30);
    let ar = ["vision_ar_enabled", "vision_ar_debug"];
    for entry in spec {
        let gated = ar.iter().any(|key| entry.get("key").text_eq(key));
        assert_eq!(entry.get("requiresCapability").text_eq("web_lab"), gated);
    }
    let enable_ar = Value::object([
        ("vision_ar_enabled", Value::Bool(true)),
        ("vision_ar_debug", Value::Bool(true)),
        ("mini_hud_enabled", Value::Bool(true)),
    ]);
    for enabled in [true, false] {
        settings.update(&enable_ar).unwrap();
        settings.set_capability("web_lab", enabled).unwrap();
        let saved = settings.read().unwrap();
        assert_eq!(resolve_capabilities(&saved).get("web_lab").truth(), enabled);
        assert!(ar.iter().all(|key| !saved.get(key).truth()));
        assert!(saved.get("mini_hud_enabled").truth());
    }
}
