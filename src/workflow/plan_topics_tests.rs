use super::*;
use serde_json::json;

fn policy(settings: &serde_json::Value) -> Policy {
    Policy::decode(
        &serde_json::to_vec(&json!({
            "version":1,"write_paths":["src"],"timeout_seconds":120,"attempts":1,
            "planning":settings,
            "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
        }))
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn paths_use_whole_words_and_exact_prefixes() {
    use Topic::{Contract, Database, Money, PersonalData, SignIn};
    let rules =
        policy(&json!({"topics":{"money":["src/pay/"],"personal_data":["src/profile.rs"]}}));
    for (file, expected) in [
        ("src/author.rs", None),
        ("Author.java", None),
        ("authority.rs", None),
        ("SQLiteStore.rs", None),
        ("signing2.rs", None),
        ("src/tokenizer.rs", None),
        ("docs/signing.md", None),
        ("src/immigration.rs", None),
        ("src/payment.rs", None),
        ("db/migrate.rb", None),
        ("openapi/example.yaml", None),
        ("open-api/example.yaml", None),
        ("async/api.json", None),
        ("app/LoginController.php", Some(SignIn)),
        ("oauth2.rs", Some(SignIn)),
        ("src/oauth2/client.rs", Some(SignIn)),
        ("login2.ts", Some(SignIn)),
        ("2login.ts", Some(SignIn)),
        ("JWTAuth.java", Some(SignIn)),
        ("OAuthClient.kt", Some(SignIn)),
        ("oauth.rs", Some(SignIn)),
        ("DBMigration.php", Some(Database)),
        ("SQLMigrations/x.php", Some(Database)),
        ("db/migrate/1_add.rb", Some(Database)),
        ("DB/Migrations/2.SQL", Some(Database)),
        ("src/newMigration.rs", Some(Database)),
        ("db/schema.prisma", Some(Database)),
        ("schema.rb", Some(Database)),
        ("x.SQL", Some(Database)),
        ("src/auth/routes.rs", Some(SignIn)),
        ("signIn.ts", Some(SignIn)),
        ("sign-in.ts", Some(SignIn)),
        ("checkPermissions.js", Some(SignIn)),
        ("api/foo.proto", Some(Contract)),
        ("spec/OPENAPI-v1.YML", Some(Contract)),
        ("OpenAPI.yaml", Some(Contract)),
        ("openApi.json", Some(Contract)),
        ("open-api.yml", Some(Contract)),
        ("AsyncAPI.yaml", Some(Contract)),
        ("src/pay/file", Some(Money)),
        ("src/profile.rs", Some(PersonalData)),
    ] {
        let files = vec![PathBuf::from(file)];
        assert_eq!(
            found(&files, &rules),
            expected.map(|topic| (topic, files)).into_iter().collect(),
            "{file}"
        );
    }
}

#[test]
fn preview_preserves_legacy_planning_and_warns_about_missing_paths() {
    let legacy = policy(&json!({}));
    let preview = serde_json::to_value(legacy.plan()).unwrap();
    assert_eq!(
        preview["planning"],
        json!({"always":false,"above_lines":null,"paths":[]})
    );
    assert!(preview.get("planning_warnings").is_none());
    assert_eq!(
        legacy.previous_fingerprint(),
        super::super::resume::ORIGINAL
    );
    assert_eq!(
        legacy.prompt_fingerprint(),
        "a3091f9f2db6265133654bd92fb692a03220c4511e07cfff60def812c6bac91a"
    );
    let snapshot: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/prompts.json")).unwrap();
    let prompt = legacy
        .document
        .prompts
        .render(
            crate::prompts::PLANNING,
            &[("paths", r#"["app"]"#), ("context", r#""task""#)],
        )
        .unwrap();
    assert_eq!(snapshot["planning"]["output"], prompt);
    let enabled = policy(&json!({"topics":{}}));
    assert_ne!(legacy.prompt_fingerprint(), enabled.prompt_fingerprint());
    let preview = serde_json::to_value(enabled.plan()).unwrap();
    let warnings = preview["planning_warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2);
    assert!(
        warnings[0]
            .as_str()
            .unwrap()
            .contains("money and personal data")
    );
    assert!(warnings[1].as_str().unwrap().contains("file names"));
    let covered = policy(
        &json!({"topics":{"database":["db"],"money":["pay"],"sign_in":["users"],"personal_data":["profile"],"contract":["api"]}}),
    );
    assert!(
        serde_json::to_value(covered.plan())
            .unwrap()
            .get("planning_warnings")
            .is_none()
    );
}

#[test]
fn reject_unknown_keys_and_nonliteral_paths() {
    for topics in [
        json!(null),
        json!([]),
        json!({"unknown":[]}),
        json!({"contract":["../api"]}),
        json!({"money":["pay/*"]}),
    ] {
        let rules = json!({"topics":topics});
        assert!(
            !serde_json::from_value::<Settings>(rules)
                .is_ok_and(|settings| settings.validate().is_ok())
        );
    }
}

#[test]
fn a_stored_claim_must_cover_every_matching_path() -> anyhow::Result<()> {
    let rules = policy(&json!({"topics":{}}));
    let mut document = json!({"approach":"update","files":["a.sql","b.sql"],"reused_code":[],
        "risks":[],"test_plan":["check"],"open_questions":[],"estimated_lines":1});
    for claims in [json!([]), json!([{"topic":"database","files":["a.sql"]}])] {
        document["topics"] = claims;
        let plan: TechnicalPlan = serde_json::from_value(document.clone())?;
        assert!(matches!(
            plan.check_topics(&rules, true),
            Err(WorkflowError::StalePlan)
        ));
    }
    Ok(())
}

#[test]
fn stop_keeps_the_topics_when_the_path_is_unsafe_or_too_long() {
    use crate::secret_scan::Scanner;
    let topics = names([Topic::Database, Topic::Money, Topic::Contract]);
    for file in [
        format!("{}.sql", "a".repeat(300)),
        format!("ghp_{}.sql", "a".repeat(36)),
    ] {
        let path = PathBuf::from(file);
        let message =
            crate::stop_reason::plan_topic(&topics, &BTreeSet::from([&path]), Scanner::default());
        assert_eq!(
            message,
            "The change touches the database, money and a contract other modules use. The plan did not name this."
        );
    }
}

#[test]
fn migration_configuration_and_topic_prefixes_can_overlap() -> anyhow::Result<()> {
    let mut rules = policy(&json!({"topics":{"money":["src/ledger"]}}));
    rules.document.migrations = Some(serde_json::from_value(json!({
        "paths":["src/ledger"], "engine":"sqlite",
        "apply_all":["/bin/true"],"apply_one":["/bin/true"],"rollback_one":["/bin/true"]
    }))?);
    let files = [PathBuf::from("src/ledger/step.rb")];
    let evidence = found(&files, &rules);
    assert_eq!(evidence[&Topic::Database], files);
    assert_eq!(evidence[&Topic::Money], files);
    Ok(())
}
