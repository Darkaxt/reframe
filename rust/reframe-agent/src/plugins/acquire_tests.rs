//! Synthetic tests for user-scoped plugin acquisition and commit guards.
use super::*;

struct Prompt(bool);
impl Ui for Prompt {
    fn delta(&mut self, _: &str) -> Result<()> {
        Ok(())
    }
    fn approve(&mut self, _: &str, _: &Value) -> bool {
        self.0
    }
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, value.to_string()).unwrap();
}

#[test]
fn catalog_refusal_no_fetch_and_approved_fallback_persists_once() {
    let tmp = tempfile::tempdir().unwrap();
    let load = || Catalog::load(tmp.path(), tmp.path(), &Startup::default()).unwrap();
    let cancel = AtomicBool::new(false);
    let mut ui = Prompt(false);
    let cat = load();
    let refused = cat.bootstrap_with_clock(100, &mut ui, &cancel, |_, _, _| panic!());
    assert_eq!(refused.status, BootstrapStatus::Refused);
    assert!(!refused.should_retry_lookup());
    assert!(!tmp.path().join("plugins/reframe.dpapi").exists());

    ui.0 = true;
    let mut calls = vec![];
    let installed = cat.bootstrap_with_clock(100, &mut ui, &cancel, |git, _, dir| {
        calls.push(git);
        if !git {
            fs::write(dir.join("incomplete"), "partial").unwrap();
            return Err("gcs_unavailable");
        }
        assert!(!dir.join("incomplete").exists());
        fs::create_dir(dir.join(".claude-plugin")).unwrap();
        fs::write(
            dir.join(".claude-plugin/marketplace.json"),
            json!({"name":OFFICIAL,"plugins":[]}).to_string(),
        )
        .unwrap();
        Ok(())
    });
    assert_eq!(installed.status, BootstrapStatus::Installed);
    assert_eq!(installed.notice_secs, Some(7));
    assert!(installed.should_retry_lookup());
    assert_eq!(calls, [false, true]);

    let again = load().bootstrap_with_clock(200, &mut ui, &cancel, |_, _, _| panic!());
    assert_eq!(again.status, BootstrapStatus::AlreadyInstalled);
    assert!(again.should_retry_lookup());
}

#[test]
fn bootstrap_policy_block_is_read_only_and_durable_record_survives_reload() {
    struct NoPrompt;
    impl Ui for NoPrompt {
        fn delta(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            panic!("prohibited download must not prompt")
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let mut no_prompt = NoPrompt;

    // Policy-blocked reports PolicyBlocked read-only without prompting or writing overlay (#768).
    let blocked_start = Startup {
        trusted: json!({"blockedMarketplaces":[{"source":"github","repo":"anthropics/claude-plugins-official"}]}),
        ..Default::default()
    };
    let cat = Catalog::load(tmp.path(), tmp.path(), &blocked_start).unwrap();
    assert!(!cat.startup_offer());
    let out = cat.bootstrap_with_clock(500, &mut no_prompt, &cancel, |_, _, _| panic!());
    assert_eq!(out.status, BootstrapStatus::PolicyBlocked);
    assert!(!tmp.path().join("plugins/reframe.dpapi").exists());

    // Cancellation during prompt leaves store unchanged.
    struct CancelOnApprove<'a>(&'a AtomicBool);
    impl Ui for CancelOnApprove<'_> {
        fn delta(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            self.0.store(true, Ordering::Release);
            true
        }
    }
    let open_cat = Catalog::load(tmp.path(), tmp.path(), &Startup::default()).unwrap();
    let mut cancel_ui = CancelOnApprove(&cancel);
    let cancelled = open_cat.bootstrap_with_clock(500, &mut cancel_ui, &cancel, |_, _, _| panic!());
    assert_eq!(cancelled.status, BootstrapStatus::Cancelled);
    assert!(!tmp.path().join("plugins/reframe.dpapi").exists());
    cancel.store(false, Ordering::Release);

    // Separately authorized durable policy record survives reload and suppresses prompts.
    store::update(tmp.path(), &open_cat.state, |s| {
        s["bootstrap"] = json!({"reason":"policy_blocked","last":500,"count":0,"next":0});
    })
    .unwrap();
    let reloaded = Catalog::load(tmp.path(), tmp.path(), &Startup::default()).unwrap();
    assert_eq!(reloaded.state["bootstrap"]["reason"], "policy_blocked");
    assert!(!reloaded.startup_offer());
    let blocked_again = reloaded.bootstrap_with_clock(600, &mut no_prompt, &cancel, |_, _, _| panic!());
    assert_eq!(blocked_again.status, BootstrapStatus::PolicyBlocked);

    // Transient failure reports 8s notice and respects backoff clock; legacy state is retried.
    let mut ui = Prompt(true);
    let tmp2 = tempfile::tempdir().unwrap();
    write_json(
        &tmp2.path().join("settings.json"),
        &json!({"officialMarketplaceAutoInstallAttempted": true}),
    );
    let cat2 = Catalog::load(tmp2.path(), tmp2.path(), &Startup::default()).unwrap();
    assert!(cat2.startup_offer());
    let fail = cat2.bootstrap_with_clock(1000, &mut ui, &cancel, |_, _, _| Err("gcs_unavailable"));
    assert_eq!(fail.status, BootstrapStatus::TransientFailure);
    assert_eq!(fail.notice_secs, Some(8));
    let cat2_reloaded = Catalog::load(tmp2.path(), tmp2.path(), &Startup::default()).unwrap();
    let skipped = cat2_reloaded.bootstrap_with_clock(1001, &mut ui, &cancel, |_, _, _| panic!());
    assert_eq!(skipped.status, BootstrapStatus::Skipped);
}

#[test]
fn bootstrap_revalidates_before_git_fallback_and_at_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let mut ui = Prompt(true);
    let cat = Catalog::load(tmp.path(), tmp.path(), &Startup::default()).unwrap();

    // Policy/settings change during mirror attempt must abort before Git fallback (#761).
    let mut calls = Vec::new();
    let blocked = cat.bootstrap_with_clock(100, &mut ui, &cancel, |git, _, _| {
        calls.push(git);
        write_json(
            &tmp.path().join("settings.json"),
            &json!({"blockedMarketplaces":[{"source":"github","repo":"anthropics/claude-plugins-official"}]}),
        );
        Err("gcs_unavailable")
    });
    assert_eq!(calls, vec![false]);
    assert_eq!(blocked.status, BootstrapStatus::Cancelled);
    assert!(!tmp.path().join("plugins/reframe.dpapi").exists());

    // Cancellation set before commit must abort without persisting the catalog.
    let tmp2 = tempfile::tempdir().unwrap();
    let cat2 = Catalog::load(tmp2.path(), tmp2.path(), &Startup::default()).unwrap();
    let cancelled = cat2.bootstrap_with_clock(100, &mut ui, &cancel, |_, _, dir| {
        fs::create_dir(dir.join(".claude-plugin")).unwrap();
        fs::write(
            dir.join(".claude-plugin/marketplace.json"),
            json!({"name":OFFICIAL,"plugins":[]}).to_string(),
        )
        .unwrap();
        cancel.store(true, Ordering::Release);
        Ok(())
    });
    assert_eq!(cancelled.status, BootstrapStatus::Cancelled);
    assert!(!tmp2.path().join("plugins/reframe.dpapi").exists());
}

#[test]
fn final_bootstrap_failure_cannot_publish_stale_backoff() {
    for registered in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cat = Catalog::load(home, home, &Startup::default()).unwrap();
        let mut calls = Vec::new();
        let outcome = cat.bootstrap_with_clock(100, &mut Prompt(true), &AtomicBool::new(false), |git, source, _| {
            calls.push(git);
            if !git {
                return Err("gcs_unavailable");
            }
            if registered {
                let other = home.join("external");
                write_json(
                    &other.join(".claude-plugin/marketplace.json"),
                    &json!({"name":OFFICIAL,"plugins":[]}),
                );
                write_json(
                    &home.join("plugins/known_marketplaces.json"),
                    &json!({(OFFICIAL):{"installLocation":other,"source":source}}),
                );
                Err("git_unavailable")
            } else {
                write_json(&home.join("settings.json"), &json!({"blockedMarketplaces":[source]}));
                Ok(()) // missing manifest
            }
        });
        assert_eq!(calls, [false, true]);
        assert_eq!(
            outcome.status,
            if registered {
                BootstrapStatus::AlreadyInstalled
            } else {
                BootstrapStatus::Cancelled
            }
        );
        assert_eq!(outcome.should_retry_lookup(), registered);
        assert!(!home.join("plugins/reframe.dpapi").exists());
    }
}

#[test]
fn bootstrap_retry_clock_obeys_incremented_count_and_cap() {
    let mut state = Value::Null;
    for n in 1..=10 {
        state = failure(&state, "gcs_unavailable", 10);
        let at = 10 + ((3600u64 << n).min(7 * 86400));
        assert!(!retry(&state, at - 1));
        assert_eq!(retry(&state, at), n < 10);
    }
    assert!(!retry(&json!({"reason":"policy_blocked"}), u64::MAX));
}

#[test]
fn qualified_dependency_graph_distinguishes_two_markets_and_enforces_allowlist() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let mkt_a = home.join("mkt-a");
    let mkt_b = home.join("mkt-b");
    write_json(
        &mkt_a.join(".claude-plugin/marketplace.json"),
        &json!({
            "name": "market-a",
            "plugins": [
                {"name": "app", "source": "./app", "dependencies": ["base@^1.0.0"]},
                {"name": "cross", "source": "./cross", "dependencies": [{"name": "base", "marketplace": "market-b"}]},
                {"name": "base", "source": "./base"}
            ]
        }),
    );
    write_json(
        &mkt_a.join("app/.claude-plugin/plugin.json"),
        &json!({"name":"app","dependencies":["base@^1.0.0"]}),
    );
    write_json(
        &mkt_a.join("cross/.claude-plugin/plugin.json"),
        &json!({"name":"cross","dependencies":[{"name":"base","marketplace":"market-b"}]}),
    );
    write_json(&mkt_a.join("base/.claude-plugin/plugin.json"), &json!({"name":"base"}));

    write_json(
        &mkt_b.join(".claude-plugin/marketplace.json"),
        &json!({"name": "market-b", "plugins": [{"name": "base", "source": "./base"}]}),
    );
    write_json(&mkt_b.join("base/.claude-plugin/plugin.json"), &json!({"name":"base"}));

    write_json(
        &home.join("plugins/known_marketplaces.json"),
        &json!({
            "market-a": {"installLocation": mkt_a, "source": {"source":"url","url":"https://example.com/a"}},
            "market-b": {"installLocation": mkt_b, "source": {"source":"url","url":"https://example.com/b"}}
        }),
    );
    // Enable app@market-a and base@market-b (NOT base@market-a): app@market-a must be demoted!
    write_json(
        &home.join("plugins/installed_plugins.json"),
        &json!({
            "version": 2,
            "plugins": {
                "app@market-a": [{"scope": "user", "installPath": mkt_a.join("app")}],
                "base@market-b": [{"scope": "user", "installPath": mkt_b.join("base")}]
            }
        }),
    );
    write_json(
        &home.join("settings.json"),
        &json!({"enabledPlugins": {"app@market-a": true, "base@market-b": true}}),
    );

    let cat = Catalog::load(home, home, &Startup::default()).unwrap();
    assert!(!cat.plugins.iter().any(|p| p.id == "app@market-a"));
    assert!(cat.plugins.iter().any(|p| p.id == "base@market-b"));
    // Imported data path uses sanitized plugin ID (#757).
    let base_b = cat.plugins.iter().find(|p| p.id == "base@market-b").unwrap();
    assert_eq!(base_b.data, home.join("plugins/data/base-market-b"));

    // Cross-market install of cross@market-a succeeds when base@market-b is already enabled (already-enabled exception).
    let mut ui = Prompt(true);
    let cancel = Arc::new(AtomicBool::new(false));
    assert!(cat.install("cross@market-a", home, &mut ui, &cancel, |_| {}).is_ok());

    // Without base@market-b enabled and without allowCrossMarketplaceDependenciesOn, cross-market auto-install is blocked.
    write_json(&home.join("settings.json"), &json!({"enabledPlugins": {}}));
    let cat2 = Catalog::load(home, home, &Startup::default()).unwrap();
    assert!(cat2.install("cross@market-a", home, &mut ui, &cancel, |_| {}).is_err());
}

#[test]
fn install_repairs_missing_cache_folder_and_revalidates_on_concurrent_change() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let mkt = home.join("mkt");
    write_json(
        &mkt.join(".claude-plugin/marketplace.json"),
        &json!({"name":"m","plugins":[{"name":"demo","source":"./demo"}]}),
    );
    write_json(&mkt.join("demo/.claude-plugin/plugin.json"), &json!({"name":"demo"}));
    write_json(
        &home.join("plugins/known_marketplaces.json"),
        &json!({"m":{"installLocation":mkt,"source":{"source":"url","url":"https://example.com/m"}}}),
    );

    let mut ui = Prompt(true);
    let cancel = Arc::new(AtomicBool::new(false));
    let cat = Catalog::load(home, home, &Startup::default()).unwrap();
    cat.install("demo@m", home, &mut ui, &cancel, |_| {}).unwrap();

    // Remove only the synthetic cache folder; reinstall must repair instead of short-circuiting (#753).
    let loaded = Catalog::load(home, home, &Startup::default()).unwrap();
    let old_path = loaded.state["installed"]["demo@m"]["installPath"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::remove_dir_all(&old_path).unwrap();
    let broken = Catalog::load(home, home, &Startup::default()).unwrap();
    assert!(broken.plugins.is_empty());
    broken.install("demo@m", home, &mut ui, &cancel, |_| {}).unwrap();
    let repaired = Catalog::load(home, home, &Startup::default()).unwrap();
    assert!(repaired.plugins.iter().any(|p| p.id == "demo@m"));

    // Settings change during approval callback must abort with review-again (#761).
    struct MutatingApprove {
        settings_path: PathBuf,
    }
    impl Ui for MutatingApprove {
        fn delta(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            fs::write(&self.settings_path, r#"{"enabledPlugins":{"other@m":true}}"#).unwrap();
            true
        }
    }
    let mut mut_ui = MutatingApprove {
        settings_path: home.join("settings.json"),
    };
    let err = repaired
        .install("demo@m", home, &mut mut_ui, &cancel, |_| {})
        .unwrap_err();
    assert!(err.contains("review again"));

    // Second scope added during uninstall approval must abort without stale commit or cleanup (#761).
    struct AddScopeOnUninstall {
        reg_path: PathBuf,
        install_path: String,
    }
    impl Ui for AddScopeOnUninstall {
        fn delta(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            write_json(
                &self.reg_path,
                &json!({"version":2,"plugins":{"demo@m":[{"scope":"project","projectPath":"C:/other","installPath":self.install_path}]}}),
            );
            true
        }
    }
    let fresh_after = Catalog::load(home, home, &Startup::default()).unwrap();
    let cur_path = fresh_after.state["installed"]["demo@m"]["installPath"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut scope_ui = AddScopeOnUninstall {
        reg_path: home.join("plugins/installed_plugins.json"),
        install_path: cur_path.clone(),
    };
    let uerr = fresh_after
        .uninstall("demo@m", &mut scope_ui, &cancel, |_| panic!())
        .unwrap_err();
    assert!(uerr.contains("review again"));
    assert!(Path::new(&cur_path).exists());
}

#[test]
fn install_revalidates_before_every_package_and_compares_full_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let mkt = home.join("mkt");
    write_json(
        &mkt.join(".claude-plugin/marketplace.json"),
        &json!({
            "name": "m",
            "plugins": [
                {"name": "dep", "source": "./dep"},
                {"name": "app", "source": "./app", "dependencies": ["dep"]}
            ]
        }),
    );
    write_json(
        &mkt.join("dep/.claude-plugin/plugin.json"),
        &json!({
            "name": "dep",
            "userConfig": {"mode": {"type": "string", "title": "Mode", "description": "Choose fixture mode", "default": "fast"}}
        }),
    );
    write_json(
        &mkt.join("app/.claude-plugin/plugin.json"),
        &json!({"name": "app", "dependencies": ["dep"]}),
    );
    write_json(
        &home.join("plugins/known_marketplaces.json"),
        &json!({"m":{"installLocation":mkt,"source":{"source":"url","url":"https://example.com/m"}}}),
    );

    // Policy/settings change during the first package's options dialog must stop before fetching the second (#761).
    struct MutateOnFirstOptions {
        settings_path: PathBuf,
    }
    impl Ui for MutateOnFirstOptions {
        fn delta(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            true
        }
        fn lsp_setup(&mut self, _: Value) -> Result<Value> {
            write_json(&self.settings_path, &json!({"enabledPlugins": {"other@m": true}}));
            Ok(json!({"mode": "fast"}))
        }
    }
    let cat = Catalog::load(home, home, &Startup::default()).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut opt_ui = MutateOnFirstOptions {
        settings_path: home.join("settings.json"),
    };
    let mut fetches = 0usize;
    let err = cat
        .install_with(
            "app@m",
            &mut opt_ui,
            &cancel,
            |_| {},
            |e, dest| {
                fetches += 1;
                package::obtain(home, home, &e.base, &e.manifest["source"], dest, &cancel)
            },
        )
        .unwrap_err();
    assert!(opt_ui.settings_path.is_file(), "options callback did not run");
    assert!(err.contains("review again"));
    assert_eq!(fetches, 1);

    // Changing a non-source manifest field during approval must also fail full-manifest revalidation.
    struct MutateManifestOnApprove {
        manifest_path: PathBuf,
    }
    impl Ui for MutateManifestOnApprove {
        fn delta(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            write_json(
                &self.manifest_path,
                &json!({
                    "name": "m",
                    "plugins": [
                        {"name": "dep", "source": "./dep", "description": "changed"},
                        {"name": "app", "source": "./app", "dependencies": ["dep"]}
                    ]
                }),
            );
            true
        }
    }
    let cat2 = Catalog::load(home, home, &Startup::default()).unwrap();
    let mut mf_ui = MutateManifestOnApprove {
        manifest_path: mkt.join(".claude-plugin/marketplace.json"),
    };
    let mut fetches2 = 0usize;
    let err2 = cat2
        .install_with(
            "dep@m",
            &mut mf_ui,
            &cancel,
            |_| {},
            |e, dest| {
                fetches2 += 1;
                package::obtain(home, home, &e.base, &e.manifest["source"], dest, &cancel)
            },
        )
        .unwrap_err();
    assert!(err2.contains("review again"));
    assert_eq!(fetches2, 0);
}

#[test]
fn install_preserves_shared_cache_retires_before_exclusive_cleanup_and_surfaces_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let other_project = home.join("other-project");
    fs::create_dir_all(&other_project).unwrap();
    let mkt = home.join("mkt");
    write_json(
        &mkt.join(".claude-plugin/marketplace.json"),
        &json!({"name":"m","plugins":[{"name":"demo","source":"./demo"}]}),
    );
    write_json(&mkt.join("demo/.claude-plugin/plugin.json"), &json!({"name":"demo"}));
    write_json(
        &home.join("plugins/known_marketplaces.json"),
        &json!({"m":{"installLocation":mkt,"source":{"source":"url","url":"https://example.com/m"}}}),
    );

    let mut ui = Prompt(true);
    let cancel = Arc::new(AtomicBool::new(false));
    let cat = Catalog::load(home, home, &Startup::default()).unwrap();
    cat.install("demo@m", home, &mut ui, &cancel, |_| {}).unwrap();

    let first = Catalog::load(home, home, &Startup::default()).unwrap();
    let shared_path = first.state["installed"]["demo@m"]["installPath"]
        .as_str()
        .unwrap()
        .to_owned();

    // Project-scope registration in both this project and another project preserves the shared cache on reinstall (#753).
    write_json(
        &home.join("plugins/installed_plugins.json"),
        &json!({
            "version": 2,
            "plugins": {
                "demo@m": [
                    {"scope": "project", "projectPath": home, "installPath": shared_path},
                    {"scope": "project", "projectPath": other_project, "installPath": shared_path}
                ]
            }
        }),
    );
    let shared_cat = Catalog::load(home, home, &Startup::default()).unwrap();
    let mut retired_shared = Vec::new();
    shared_cat
        .install("demo@m", home, &mut ui, &cancel, |id| {
            retired_shared.push(id.to_owned())
        })
        .unwrap();
    assert!(Path::new(&shared_path).exists());
    assert!(retired_shared.is_empty());
    let after_shared = Catalog::load(home, home, &Startup::default()).unwrap();
    assert!(after_shared.plugins.iter().any(|p| p.id == "demo@m"));

    // Even a registration from another project alone preserves its referenced cache.
    let second_path = after_shared.state["installed"]["demo@m"]["installPath"]
        .as_str()
        .unwrap()
        .to_owned();
    write_json(
        &home.join("plugins/installed_plugins.json"),
        &json!({
            "version": 2,
            "plugins": {
                "demo@m": [
                    {"scope": "project", "projectPath": other_project, "installPath": second_path}
                ]
            }
        }),
    );
    let other_proj_cat = Catalog::load(home, home, &Startup::default()).unwrap();
    other_proj_cat
        .install("demo@m", home, &mut ui, &cancel, |_| {})
        .unwrap();
    assert!(Path::new(&second_path).exists());

    // A project may register a distinct plugin nested inside the replaced package.
    let nested = Catalog::load(home, home, &Startup::default()).unwrap();
    let child = Path::new(nested.state["installed"]["demo@m"]["installPath"].as_str().unwrap()).join("child");
    let manifest = child.join(".claude-plugin/plugin.json");
    write_json(&manifest, &json!({"name":"child"}));
    write_json(
        &home.join("plugins/installed_plugins.json"),
        &json!({"version":2,"plugins":{"child@m":[{"scope":"project","projectPath":other_project,"installPath":child}]}}),
    );
    Catalog::load(home, home, &Startup::default())
        .unwrap()
        .install("demo@m", home, &mut ui, &cancel, |_| panic!())
        .unwrap();
    assert!(manifest.is_file());

    // Exclusive replacement retires affected plugin BEFORE removing the superseded cache.
    write_json(
        &home.join("plugins/installed_plugins.json"),
        &json!({"version": 2, "plugins": {}}),
    );
    let exclusive_cat = Catalog::load(home, home, &Startup::default()).unwrap();
    let exclusive_old = exclusive_cat.state["installed"]["demo@m"]["installPath"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut retired = Vec::new();
    exclusive_cat
        .install("demo@m", home, &mut ui, &cancel, |id| {
            retired.push((id.to_owned(), Path::new(&exclusive_old).exists()));
        })
        .unwrap();
    assert_eq!(retired, vec![("demo@m".to_owned(), true)]);
    assert!(!Path::new(&exclusive_old).exists());

    // Failed exclusive cleanup surfaces an error and retains the unremoved cache pointer (#753).
    let locked_cat = Catalog::load(home, home, &Startup::default()).unwrap();
    let locked_old = locked_cat.state["installed"]["demo@m"]["installPath"]
        .as_str()
        .unwrap()
        .to_owned();
    let lock_file = Path::new(&locked_old).join("held-for-cleanup.txt");
    fs::write(&lock_file, b"fixture").unwrap();
    let hold = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&lock_file)
            .unwrap()
    };
    let cleanup_err = locked_cat
        .install("demo@m", home, &mut ui, &cancel, |_| {})
        .unwrap_err();
    assert!(cleanup_err.contains("failed to remove superseded cache"));
    let after_fail = Catalog::load(home, home, &Startup::default()).unwrap();
    assert!(after_fail.state["pendingCleanup"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(locked_old.as_str()))));
    assert!(after_fail.plugins.iter().any(|p| p.id == "demo@m"));
    drop(hold);

    // Relative session plugin directories have an independent identity and no registration.
    let package = Path::new(after_fail.state["installed"]["demo@m"]["installPath"].as_str().unwrap());
    let child = package.join("inline");
    let manifest = child.join(".claude-plugin/plugin.json");
    write_json(&manifest, &json!({"name":"inline"}));
    let start = Startup {
        dirs: vec![PathBuf::from("inline")],
        ..Default::default()
    };
    let inline = Catalog::load(home, package, &start).unwrap();
    assert!(inline.plugins.iter().any(|p| p.name == "inline"));
    inline.uninstall("demo@m", &mut ui, &cancel, |_| {}).unwrap();
    assert!(manifest.is_file());
}
