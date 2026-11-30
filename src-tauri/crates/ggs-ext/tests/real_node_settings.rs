//! The `extensionHost` setting's reach into the spawn policy (`prefer_real_node`): the
//! Settings dialog's pick in `~/.ggs/settings.json` selects the real-Node host for `node`
//! backends, and an explicit `GGS_USE_BOA=1` still overrides it. This file runs in its own
//! process, so the environment writes here cannot race another test's.

#[test]
fn the_extension_host_setting_flips_the_spawn_policy() {
    let dir = std::env::temp_dir().join(format!("ggs-ext-host-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        r#"{"theme": "dark-modern", "extensionHost": "node"}"#,
    )
    .unwrap();
    // The whole file read half rides on this escape hatch (`settings_prefer_real_node`
    // prefers it over HOME — the same handle the app's own test seams use).
    std::env::set_var("GGS_SETTINGS_DIR", &dir);
    std::env::remove_var("GGS_REAL_NODE");
    std::env::remove_var("GGS_USE_BOA");
    assert!(ggs_ext::prefer_real_node(), "extensionHost: node prefers the real-Node host");

    std::env::set_var("GGS_USE_BOA", "1");
    assert!(
        !ggs_ext::prefer_real_node(),
        "GGS_USE_BOA=1 still forces the bundled sidecar over the setting"
    );
    std::env::remove_var("GGS_USE_BOA");

    std::fs::write(dir.join("settings.json"), r#"{"extensionHost": "bundled"}"#).unwrap();
    assert!(
        !ggs_ext::prefer_real_node(),
        "extensionHost: bundled keeps the Boa sidecar"
    );

    std::env::remove_var("GGS_SETTINGS_DIR");
    let _ = std::fs::remove_dir_all(&dir);
}
