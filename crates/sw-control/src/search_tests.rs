//! `search` in the control database: on until said otherwise, off by itself without a Neural Engine, written only by a PUT
//! that asks, and kept by an import that leaves it out.
use super::*;
use serde_json::{Value, json};

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn analysis(c: &mut Control) -> sw_api::Item<Value> {
    let id = c.installation().clone();
    owner(c, |a| a.resource(ResourceKind::Analysis, &id)).unwrap()
}

fn put(c: &mut Control, search: Value, opted: bool) -> Result<bool> {
    let item = analysis(c);
    let mut body = item.value;
    body.as_object_mut().unwrap().remove("models");
    body["search"] = search;
    let (id, version) = (c.installation().clone(), item.version.into());
    let fields = AnalysisFields {
        search: opted,
        ..AnalysisFields::default()
    };
    owner(c, |a| {
        a.put_analysis(
            ResourceKind::Analysis,
            &id,
            Condition::Match(version),
            body,
            fields,
        )
    })
    .map(|item| item.value["search"]["enabled"].as_bool().unwrap())
}

#[test]
fn search_is_written_only_when_asked_and_kept_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    owner(&mut c, |a| a.set_installed_models(vec![])).unwrap();
    // With a Neural Engine it stays on; the question is settled once, so it isn't turned off later either.
    assert!(!owner(&mut c, |a| a.settle_search(true)).unwrap());
    assert!(!owner(&mut c, |a| a.settle_search(false)).unwrap());
    assert_eq!(analysis(&mut c).value["search"], json!({"enabled": true}));
    let off = json!({"enabled": false});
    assert!(put(&mut c, off.clone(), false).unwrap());
    assert!(!put(&mut c, off, true).unwrap());
    for bad in [Value::Null, json!({}), json!({"enabled": 1})] {
        assert!(put(&mut c, bad, true).is_err());
    }
    assert!(!put(&mut c, json!({"enabled": true}), false).unwrap());

    // An import: kept when left out, written when there, and refused in an old schema.
    let export = |c: &mut Control, schema| owner(c, |a| a.export_config_schema(schema)).unwrap().1;
    assert!(!export(&mut c, 1).contains("search"));
    let file = export(&mut c, 2);
    let mut table: toml::Table = toml::from_str(&file).unwrap();
    let settings = table["analysis"].as_table_mut().unwrap();
    assert_eq!(
        settings.remove("search").unwrap()["enabled"].as_bool(),
        Some(false)
    );
    let import = |c: &mut Control, table: &toml::Table| -> Result<()> {
        let text = toml::to_string(table).unwrap();
        owner(c, |a| {
            let version = a.config_version()?;
            a.import_config(Condition::Match(version), &text)
                .map(|_| ())
        })
    };
    import(&mut c, &table).unwrap();
    assert_eq!(analysis(&mut c).value["search"], json!({"enabled": false}));
    let on: toml::Value = toml::from_str("enabled = true").unwrap();
    table["analysis"]
        .as_table_mut()
        .unwrap()
        .insert("search".into(), on);
    import(&mut c, &table).unwrap();
    assert_eq!(analysis(&mut c).value["search"], json!({"enabled": true}));
    table.insert("schema_version".into(), toml::Value::Integer(1));
    assert!(import(&mut c, &table).is_err());
}

#[test]
fn without_a_neural_engine_search_starts_off() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    assert!(owner(&mut c, |a| a.settle_search(false)).unwrap());
    assert_eq!(analysis(&mut c).value["search"], json!({"enabled": false}));
    assert!(put(&mut c, json!({"enabled": true}), true).unwrap());
    assert!(!owner(&mut c, |a| a.settle_search(false)).unwrap());
    assert_eq!(analysis(&mut c).value["search"], json!({"enabled": true}));
}
