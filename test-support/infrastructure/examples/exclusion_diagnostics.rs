//! Generate PostgreSQL exclusion diagnostics and compare them with the fixture's generated constraints.

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use wamn_codegen::build::{
    BuildRequest, DescribeMode, default_output_root, generate_prepared, prepare_source,
};
use wamn_test_infrastructure::containers;

async fn diagnostic(client: &mut sqlx::PgConnection, update: &str) -> anyhow::Result<Value> {
    sqlx::raw_sql("SET ROLE wamn_app")
        .execute(&mut *client)
        .await
        .map(drop)?;
    let result = sqlx::raw_sql(sqlx::AssertSqlSafe((update).to_string()))
        .execute(&mut *client)
        .await
        .map(drop);
    sqlx::raw_sql("RESET ROLE")
        .execute(&mut *client)
        .await
        .map(drop)?;
    let error = result.expect_err("the fixture update must violate its exclusion");
    let error = error
        .as_database_error()
        .context("expected PostgreSQL diagnostics")?;
    ensure!(
        error.code().as_deref().unwrap() == "23P01",
        "expected exclusion violation"
    );
    Ok(
        json!({"sqlstate": error.code().as_deref().unwrap(), "constraint": error.constraint().context("server constraint name")?}),
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let scratch = tempfile::tempdir()?;
    // Copy tracked source bytes, including current edits, without build output.
    let listed = Command::new("git")
        .current_dir(&root)
        .args(["ls-files", "-z", "apps", "rust-toolchain.toml"])
        .output()?;
    ensure!(listed.status.success(), "list application fixture files");
    for name in listed
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let name = std::str::from_utf8(name)?;
        let destination = scratch.path().join(name);
        std::fs::create_dir_all(destination.parent().context("fixture file parent")?)?;
        std::fs::copy(root.join(name), destination)?;
    }
    for entry in [
        "Cargo.toml",
        "crates",
        "services",
        "test-support",
        "tests",
        "wit",
        "xtask",
    ] {
        symlink(root.join(entry), scratch.path().join(entry))?;
    }

    let package = scratch.path().join("apps/platform_fixture");
    let migration = package.join("migrations/0001_initial.sql");
    let mut sql = std::fs::read_to_string(&migration)?;
    sql.push_str(
        "\nCREATE EXTENSION IF NOT EXISTS btree_gist;\n\
         ALTER TABLE inventory.widget ADD CONSTRAINT widget_maker_id_excl \
         EXCLUDE USING gist (maker_id WITH =);\n",
    );
    std::fs::write(&migration, &sql)?;

    let server = containers::start_postgres().await?;
    let database =
        wamn_test_infrastructure::identity::project(&server, "exclusion_diagnostics").await;
    let source = prepare_source(&package)?;
    let request = BuildRequest::new(
        &package,
        &default_output_root(&package),
        DescribeMode::Refresh(server.admin_url()),
    );
    generate_prepared(&request, &source, &[], None).await?;

    let mut client = wamn_postgres::connect(database.as_str()).await?;
    sqlx::raw_sql("CREATE SCHEMA inventory; GRANT USAGE ON SCHEMA inventory TO wamn_app;")
        .execute(&mut client)
        .await
        .map(drop)?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&mut client)
        .await
        .map(drop)?;
    sqlx::raw_sql(
        "GRANT SELECT, UPDATE ON inventory.widget TO wamn_app;
        INSERT INTO inventory.widget_maker (id, name)
        VALUES ('00000000-0000-4000-8000-000000000f01', 'first maker'),
               ('00000000-0000-4000-8000-000000000f02', 'second maker');
        INSERT INTO inventory.widget (code, maker_id)
        VALUES ('priority', '00000000-0000-4000-8000-000000000f01'),
               ('standard', '00000000-0000-4000-8000-000000000f02');",
    )
    .execute(&mut client)
    .await
    .map(drop)?;
    let fixture = diagnostic(&mut client, "UPDATE inventory.widget SET maker_id = (SELECT maker_id FROM inventory.widget WHERE code = 'priority') WHERE code = 'standard'").await?;
    let diagnostics = scratch.path().join("exclusion-diagnostics.json");
    std::fs::write(
        &diagnostics,
        serde_json::to_vec(&json!({"fixture": fixture}))?,
    )?;
    drop(client);
    drop(server);
    let task_target =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let task_target = if task_target.is_absolute() {
        task_target
    } else {
        root.join(task_target)
    };
    let status = Command::new(task_target.join("debug/xtask"))
        .args(["require-test-result", "--"])
        .current_dir(scratch.path())
        .env("WAMN_EXCLUSION_DIAGNOSTICS", &diagnostics)
        .env("CARGO_TARGET_DIR", scratch.path().join("target"))
        .args([
            "cargo",
            "test",
            "--manifest-path",
            "apps/Cargo.toml",
            "--locked",
            "--offline",
            "-p",
            "fixture",
            "--lib",
            "data::tests::generated_update_exclusion_from_postgres",
            "--",
            "--exact",
            "--ignored",
        ])
        .status()?;
    ensure!(
        status.success(),
        "generated exclusion test failed for the fixture"
    );
    Ok(())
}
