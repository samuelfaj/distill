use std::time::SystemTime;

use super::*;

fn catalog(tool: &str) -> ServerCatalog {
    ServerCatalog {
        tools: vec![rmcp::model::Tool::new(
            tool.to_owned(),
            "does it",
            std::sync::Arc::new(serde_json::Map::new()),
        )],
        instructions: Some("use it".to_owned()),
        ..Default::default()
    }
}

fn slot(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> CatalogSlot {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let env: Vec<acp::EnvVariable> = env
        .iter()
        .map(|(name, value)| acp::EnvVariable::new(*name, *value))
        .collect();
    CatalogSlot {
        // Tests that run at the same time change the environment of the process
        env: effective_env(std::iter::empty(), &env),
        ..CatalogSlot::new(dir, "github", "sh", &args, &env)
    }
}

fn age(slot: &CatalogSlot, age: Duration) {
    std::fs::File::options()
        .write(true)
        .open(&slot.path)
        .unwrap()
        .set_modified(SystemTime::now() - age)
        .unwrap();
}

/// The model picks tools from the catalog, so one of a differently configured server would offer it tools that do not exist.
#[test]
fn a_catalog_speaks_only_for_the_server_it_came_from() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("server.py");
    std::fs::write(&script, "v1").unwrap();
    let script = script.to_str().unwrap();

    let known = slot(dir.path(), &[script], &[("TOOLSETS", "issues")]);
    assert_eq!(known.load(), None);
    known.save(catalog("list"));
    assert_eq!(known.load(), Some(catalog("list")));

    let toolsets = |value| slot(dir.path(), &[script], &[("TOOLSETS", value)]).load();
    assert_eq!(toolsets("repos"), None, "another configuration");
    assert_eq!(slot(dir.path(), &[script], &[]).load(), None);
    assert_eq!(
        slot(dir.path(), &[script, "-v"], &[("TOOLSETS", "issues")]).load(),
        None
    );

    std::fs::write(script, "version 2").unwrap();
    assert_eq!(toolsets("issues"), None, "the script was edited");
}

/// `mcp-server-sqlite --db-path notes.db` writes to its own argument, and would otherwise start with every session.
#[test]
fn the_data_a_server_writes_does_not_retire_its_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("notes.db");
    std::fs::write(&database, "one note").unwrap();
    let args = ["--db-path", database.to_str().unwrap()];

    slot(dir.path(), &args, &[]).save(catalog("query"));
    std::fs::write(&database, "one note and another").unwrap();
    assert_eq!(slot(dir.path(), &args, &[]).load(), Some(catalog("query")));
}

/// A host that passes a run id gives every session a new value; without this the catalog would never be used.
#[test]
fn an_environment_value_that_changes_nothing_stops_counting() {
    let dir = tempfile::tempdir().unwrap();
    let run = |id: &str, toolsets: &str| {
        slot(
            dir.path(),
            &["serve"],
            &[("RUN_ID", id), ("TOOLSETS", toolsets)],
        )
    };
    run("1", "issues").save(catalog("list"));
    assert_eq!(run("2", "issues").load(), None, "it might have mattered");
    run("2", "issues").save(catalog("list"));
    assert_eq!(run("3", "issues").load(), None, "two could agree by chance");
    run("3", "issues").save(catalog("list"));
    assert_eq!(run("4", "issues").load(), Some(catalog("list")));

    // The run id stays out of it, and the value that does matter still counts
    assert_eq!(run("5", "repos").load(), None);
    run("5", "repos").save(catalog("clone"));
    assert_eq!(run("5", "repos").load(), Some(catalog("clone")));
    assert_eq!(run("5", "issues").load(), None);
}

/// A server that reads `TOOLSETS` from the shell offers other tools when the shell says something else, and that is in no configuration.
#[test]
fn an_inherited_variable_counts_like_a_configured_one() {
    let dir = tempfile::tempdir().unwrap();
    let with = |inherited: &[(&str, &str)]| {
        let mut slot = slot(dir.path(), &["serve"], &[("REGION", "eu")]);
        let inherited = inherited.iter().map(|(n, v)| (n.into(), v.into()));
        slot.env = effective_env(inherited, &[acp::EnvVariable::new("REGION", "eu")]);
        slot
    };
    with(&[("TOOLSETS", "issues"), ("REGION", "us")]).save(catalog("list"));

    let known = Some(catalog("list"));
    assert_eq!(with(&[("TOOLSETS", "issues")]).load(), known);
    assert_eq!(with(&[("TOOLSETS", "repos")]).load(), None);
    assert_eq!(with(&[]).load(), None, "the variable is gone");
}

/// `npx server@latest` can offer something new tomorrow with nothing changed on this machine.
#[test]
fn a_catalog_expires_and_is_deleted_only_much_later() {
    let dir = tempfile::tempdir().unwrap();
    let used = slot(dir.path(), &["used"], &[("RUN_ID", "1")]);
    let abandoned = slot(dir.path(), &["abandoned"], &[]);
    used.save(catalog("list"));
    abandoned.save(catalog("list"));
    age(&used, MAX_AGE + Duration::from_secs(60));
    age(&abandoned, KEEP + Duration::from_secs(60));
    assert_eq!(used.load(), None);

    // The expired file still taught which value does not matter
    for id in ["2", "3"] {
        slot(dir.path(), &["used"], &[("RUN_ID", id)]).save(catalog("list"));
    }
    let next = slot(dir.path(), &["used"], &[("RUN_ID", "4")]);
    assert_eq!(next.load(), Some(catalog("list")));
    assert!(!abandoned.path.exists());

    next.forget();
    assert_eq!(next.load(), None);
}
