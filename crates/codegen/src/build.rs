//! Compile package declarations and SQL evidence into one output tree.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use wamn_package::OperationType;
use wamn_package::manifest::AuthoredManifest;
use wamn_package::manifest::ResultClass;
use wamn_package::manifest::canonical_operation_identity;
use wamn_package::manifest::source_name::SourceName;
use wamn_package::manifest::{
    CONTROL_OWNED_RELATION_TABLES, CrudAction, StaticSqlStatementDeclaration,
    StaticSqlValueDeclaration,
};

use anyhow::{Context as _, Result, ensure};
use wamn_build_output::{COMPILED_MANIFEST_NAME, fingerprint, is_input_path, package_workspace};
use wamn_component_policy::PackageManifest;
use wamn_digest::{Digest, bytes_sha256, canonical_json_bytes};
use wamn_scalar::postgres_type;
use wamn_schema::ir::CatalogIr;

use crate::authoring::compile_authored_manifest;
use crate::build_database::{self, HistoryTable};
use crate::describe::DescribedStatement;
use crate::describe_cache::{self, Evidence};
use crate::generate::publication::{ATTACHMENTS, COMPONENTS};
use crate::generate::validation::authored_paths;
use crate::generate::{AuthoredSql, GenerationInput, StatementTransactionality};
use crate::key::ID_FIELD;
use crate::materialize::{expected_files, introspect_with_manifest, read_sql_sources, write_files};

/// Identity of the code and SQL helpers compiled into this generator.
pub const GENERATOR_ID: &str = include_str!(concat!(env!("OUT_DIR"), "/generator-id"));

/// Source of the database facts used by one build.
#[derive(Clone, Copy)]
pub enum DescribeMode<'a> {
    Cached,
    Refresh(&'a str),
    Check(&'a str),
}

impl<'a> DescribeMode<'a> {
    /// Select the requested describe operation, requiring a URL for live operations.
    pub fn from_options(url: Option<&'a str>, refresh: bool, check: bool) -> Result<Self> {
        ensure!(
            !(refresh && check),
            "--refresh-describe and --check-describe cannot be used together"
        );
        if !refresh && !check {
            return Ok(Self::Cached);
        }
        let url = url
            .filter(|url| !url.is_empty())
            .context("set DATABASE_URL")?;
        if refresh {
            Ok(Self::Refresh(url))
        } else {
            Ok(Self::Check(url))
        }
    }
}

impl std::fmt::Debug for DescribeMode<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cached => "Cached",
            Self::Refresh(_) => "Refresh",
            Self::Check(_) => "Check",
        })
    }
}

/// One package build.
#[derive(Debug)]
pub struct BuildRequest<'a> {
    pub package_root: PathBuf,
    pub output_root: PathBuf,
    pub describe: DescribeMode<'a>,
}

impl<'a> BuildRequest<'a> {
    /// Build the package at `package_root` into a directory below `output_root`.
    pub fn new(package_root: &Path, output_root: &Path, describe: DescribeMode<'a>) -> Self {
        Self {
            package_root: package_root.to_owned(),
            output_root: output_root.to_owned(),
            describe,
        }
    }
}

/// The frozen authored document and its source files.
#[derive(Debug)]
pub struct PreparedSource {
    root: PathBuf,
    snapshot: tempfile::TempDir,
    paths: Vec<PathBuf>,
    manifest: AuthoredManifest,
    wit: crate::authored_wit::Sources,
}

impl PreparedSource {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn package(&self) -> &wamn_package::manifest::PackageIdentity {
        &self.manifest.package
    }

    pub fn bases(
        &self,
    ) -> &BTreeMap<
        wamn_package::manifest::source_name::SourceName,
        wamn_package::manifest::BaseDependencyRequirement,
    > {
        &self.manifest.base_dependencies
    }

    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.manifest.components.keys().map(SourceName::as_str)
    }

    pub fn manifest(&self) -> &AuthoredManifest {
        &self.manifest
    }

    /// Refuse changes to the files frozen for KCL and code generation.
    pub fn validate_snapshot(&self) -> Result<()> {
        let paths = source_paths(&self.root)?;
        ensure!(
            paths == self.paths,
            "package sources changed during build; retry"
        );
        for path in paths {
            ensure!(
                fs::read(self.root.join(&path))? == fs::read(self.snapshot.path().join(&path))?,
                "{} changed during build; retry",
                self.root.join(path).display()
            );
        }
        Ok(())
    }
}

/// Freeze the package inputs and compile KCL once before discovery or generation.
pub fn prepare_source(root: &Path) -> Result<PreparedSource> {
    let (snapshot, paths) = snapshot_source(root)?;
    let mut manifest = compile_authored_manifest(snapshot.path())?;
    let wit = crate::authored_wit::Sources::read(snapshot.path(), &paths, &mut manifest)?;
    set_statement_paths(&mut manifest)?;
    Ok(PreparedSource {
        root: root.to_owned(),
        snapshot,
        paths,
        manifest,
        wit,
    })
}

/// The default output root of the package at `package_root`:
/// `packages/target/wamn` for both applications and nested platform packages.
#[must_use]
pub fn default_output_root(package_root: &Path) -> PathBuf {
    package_workspace(package_root).join("target/wamn")
}

/// The build output directory of `package` below `output_root`.
#[must_use]
pub fn package_output(output_root: &Path, package: &wamn_package::PackageName) -> PathBuf {
    output_root.join(package.as_str())
}

/// Generate artifacts from the same authored document that selected the build inputs.
pub async fn generate_prepared(
    request: &BuildRequest<'_>,
    source: &PreparedSource,
    bases: &[PackageManifest],
    development: Option<(
        &wamn_package::package_version::PackageVersion,
        &BTreeMap<wamn_package::PackageName, Digest>,
    )>,
) -> Result<(PackageManifest, BTreeMap<PathBuf, Digest>)> {
    let root = source.snapshot.path();
    let provisional = &source.manifest;
    let mut authored = provisional.clone();
    if let Some((version, pins)) = development {
        authored.package.version.clone_from(version);
        for dependency in authored.base_dependencies.values_mut() {
            let package = &dependency.package;
            let built = bases
                .iter()
                .find(|base| &base.package.id == package)
                .with_context(|| format!("base {package} was not built"))?;
            dependency.version.clone_from(&built.package.version);
            dependency.digest = pins[package];
        }
    }
    crate::migrations::validate_committed(&source.root, root).await?;
    crate::migrations::validate_history(root).await?;
    let sql = read_sql_sources(
        root,
        authored_paths(
            &provisional.models,
            provisional
                .custom_operations
                .values()
                .flat_map(|operation| operation.statements.values())
                .map(|statement| statement.path.as_str()),
        ),
    )?;
    for statement in &sql {
        validate_returning(&statement.path, &statement.bytes)?;
    }
    let output = package_output(&request.output_root, &provisional.package.id);
    let generation = Generation {
        root,
        output: &output,
        sources: &sql,
        bases,
        wit: &source.wit,
    };
    let input = describe_cache::inputs(root, provisional, bases, &request.output_root)?;
    let generated = match request.describe {
        DescribeMode::Cached => {
            let cached = describe_cache::read(&source.root)?;
            let evidence = describe_cache::decode(&cached, input)?;
            let manifest = apply_statement_types(authored, &evidence.statements)?;
            generate_from_evidence(&generation, manifest, evidence, None).await?
        }
        DescribeMode::Refresh(url) | DescribeMode::Check(url) => {
            let mut built = generate_live(
                url,
                &generation,
                provisional,
                &authored,
                input,
                &request.output_root,
            )
            .await?;
            if built.appended_history {
                ensure!(
                    matches!(request.describe, DescribeMode::Refresh(_)),
                    "generated history changed; run wamn build --refresh-describe"
                );
                // Verify the final migration sequence and record the evidence it produces.
                let input = describe_cache::inputs(root, provisional, bases, &request.output_root)?;
                built = generate_live(
                    url,
                    &generation,
                    provisional,
                    &authored,
                    input,
                    &request.output_root,
                )
                .await?;
                ensure!(
                    !built.appended_history,
                    "generated history did not stabilize"
                );
            }
            let bytes = describe_cache::encode(&built.evidence)?;
            if matches!(request.describe, DescribeMode::Check(_)) {
                let cached = describe_cache::read(&source.root)?;
                ensure!(
                    bytes == cached,
                    "describe cache differs from PostgreSQL; run wamn build --refresh-describe"
                );
                return Ok((built.manifest, BTreeMap::new()));
            }
            source.validate_snapshot()?;
            persist_history(&source.root, &built.files)?;
            describe_cache::write(&source.root, &bytes)?;
            built
        }
    };
    ensure!(
        !generated.appended_history,
        "stale describe cache for generated history; run wamn build --refresh-describe"
    );
    let Generated {
        manifest,
        mut files,
        ..
    } = generated;
    source
        .wit
        .stage(root, manifest.package.version.as_str(), &mut files)?;
    for path in &source.paths {
        if path.starts_with("component/wit") {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = files.entry(path.clone()) {
            entry.insert(fs::read(root.join(path))?);
        }
    }
    let canonical = canonical_json_bytes(&serde_json::to_value(&manifest)?);
    fingerprint::invalidate(&output)?;
    let outputs = write_outputs(&output, &canonical, &files)?;
    Ok((manifest, outputs))
}

fn persist_history(root: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<()> {
    for (relative, bytes) in files.iter().filter(|(path, _)| path.starts_with("history")) {
        let path = root.join(relative);
        match fs::read(&path) {
            Ok(existing) => {
                ensure!(
                    existing == *bytes,
                    "generated migration changed: {}",
                    path.display()
                );
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let parent = path.parent().context("history migration parent")?;
        fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut temporary, bytes)?;
        temporary.as_file().sync_all()?;
        match temporary.persist_noclobber(&path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                ensure!(
                    fs::read(&path)? == *bytes,
                    "generated migration changed: {}",
                    path.display()
                );
            }
            Err(error) => return Err(error.into()),
        }
        fs::File::open(parent)?.sync_all()?;
        fs::File::open(root)?.sync_all()?;
    }
    Ok(())
}

/// Freeze the non-Rust inputs before compiling or applying migrations.
fn snapshot_source(root: &Path) -> Result<(tempfile::TempDir, Vec<PathBuf>)> {
    let paths = source_paths(root)?;
    let snapshot = tempfile::tempdir()?;
    for path in &paths {
        let destination = snapshot.path().join(path);
        fs::create_dir_all(
            destination
                .parent()
                .context("source input has no directory")?,
        )?;
        fs::copy(root.join(path), destination)?;
    }
    Ok((snapshot, paths))
}

fn source_paths(root: &Path) -> Result<Vec<PathBuf>> {
    ensure!(
        !root.join(COMPILED_MANIFEST_NAME).exists(),
        "{}: author the package in wamn.k",
        root.display()
    );
    let mut directories = vec![PathBuf::new()];
    let mut paths = Vec::new();
    while let Some(relative) = directories.pop() {
        for entry in fs::read_dir(root.join(&relative))? {
            let entry = entry?;
            let path = relative.join(entry.file_name());
            if !is_input_path(Path::new(""), &path) {
                continue;
            }
            let type_ = entry.file_type()?;
            if path.starts_with("component") {
                if type_.is_dir()
                    && (Path::new(crate::authored_wit::DEPS).starts_with(&path)
                        || path.starts_with(crate::authored_wit::DEPS))
                {
                    directories.push(path);
                } else if (path == Path::new("component/wit/authored.wit")
                    || path.starts_with(crate::authored_wit::DEPS))
                    && path.extension().is_some_and(|extension| extension == "wit")
                {
                    ensure!(
                        type_.is_file(),
                        "authored WIT must be a regular file: {}",
                        entry.path().display()
                    );
                    paths.push(path);
                }
                continue;
            }
            let authored_tree = path.starts_with("migrations")
                || path.starts_with("history")
                || path.starts_with("command")
                || path.starts_with("query");
            if type_.is_dir() {
                if !matches!(path.to_str(), Some("web" | "data" | "tests")) {
                    directories.push(path);
                }
            } else if authored_tree
                || path.extension().is_some_and(|extension| extension == "k")
                || matches!(path.to_str(), Some("kcl.mod" | "kcl.mod.lock"))
            {
                ensure!(
                    type_.is_file(),
                    "authored input must be a regular file: {}",
                    entry.path().display()
                );
                paths.push(path);
            }
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

struct Generated {
    manifest: PackageManifest,
    files: BTreeMap<PathBuf, Vec<u8>>,
    evidence: Evidence,
    appended_history: bool,
}

struct Generation<'a> {
    root: &'a Path,
    output: &'a Path,
    sources: &'a [crate::materialize::SourceFile],
    bases: &'a [PackageManifest],
    wit: &'a crate::authored_wit::Sources,
}

// PostgreSQL's raw tree preserves every expression inside RETURNING, including
// expressions that pg_query's convenience walk skips.
fn validate_returning(path: &str, sql: &[u8]) -> anyhow::Result<()> {
    const RETURNING: &[u8] = b"returning";
    if !sql
        .windows(RETURNING.len())
        .any(|word| word.eq_ignore_ascii_case(RETURNING))
    {
        return Ok(());
    }
    let sql = std::str::from_utf8(sql).with_context(|| format!("{path} is not UTF-8"))?;
    let parsed = pg_query::parse(sql, pg_query::ParserOptions::DEFAULT)
        .with_context(|| format!("parse {path}"))?;
    let tree = serde_json::to_value(&parsed.protobuf)?;
    crate::sql_analysis::walk(
        &tree,
        false,
        &mut Vec::new(),
        &mut |node, in_returning, _| {
            if in_returning {
                let qualifier = node.pointer("/ColumnRef/fields/0/node/String/sval");
                anyhow::ensure!(
                    !matches!(
                        qualifier.and_then(serde_json::Value::as_str),
                        Some("old" | "new")
                    ),
                    "{path}: RETURNING cannot reference OLD or NEW, including a target alias or unqualified column with either name. Rename the alias or column, or use a different RETURNING expression."
                );
            }
            if let Some(options) = node
                .pointer("/returning_clause/options")
                .and_then(serde_json::Value::as_array)
            {
                anyhow::ensure!(
                    options.is_empty(),
                    "{path}: RETURNING WITH (OLD AS ..., NEW AS ...) is unsupported"
                );
            }
            Ok(())
        },
    )
}

async fn generate_live(
    server: &str,
    generation: &Generation<'_>,
    provisional: &AuthoredManifest,
    authored: &AuthoredManifest,
    input: Digest,
    output_root: &Path,
) -> Result<Generated> {
    let Generation {
        root,
        sources,
        bases,
        ..
    } = *generation;
    let verification = build_database::create_verification_database(server).await?;
    let built = async {
        let url = verification.url.as_str();
        let postgres = build_database::server_version(url).await?;
        describe_cache::postgres_identity(postgres)?;
        migrate(url, root, provisional, bases, output_root).await?;
        let sql = sources
            .iter()
            .map(|source| AuthoredSql::new(&source.path, &source.bytes))
            .collect::<Vec<_>>();
        let described = build_database::describe_statements(url, &sql).await?;
        let sql_digests = sql
            .iter()
            .map(|source| (source.path().to_owned(), bytes_sha256(source.bytes())))
            .collect();
        let manifest = apply_statement_types(authored.clone(), &described)?;
        let catalog = introspect_with_manifest(url, &manifest, &sql).await?;
        let evidence = Evidence {
            reads: crate::read_tables::ReadCatalog::default(),
            inputs: input,
            postgres,
            catalog,
            statements: described,
            sql: sql_digests,
        };
        generate_from_evidence(generation, manifest, evidence, Some(url)).await
    }
    .await;
    let dropped = build_database::drop_verification_database(server, &verification.name).await;
    let generated = built?;
    dropped?;
    Ok(generated)
}

async fn generate_from_evidence(
    generation: &Generation<'_>,
    mut manifest: PackageManifest,
    mut evidence: Evidence,
    live: Option<&str>,
) -> Result<Generated> {
    let Generation {
        root,
        output,
        sources,
        bases,
        wit,
    } = *generation;
    for source in sources {
        ensure!(
            evidence.sql.get(&source.path) == Some(&bytes_sha256(&source.bytes)),
            "missing or stale describe entry for {}; run wamn build --refresh-describe",
            source.path,
        );
    }
    let authored_sql = sources
        .iter()
        .map(|source| AuthoredSql::new(&source.path, &source.bytes))
        .collect::<Vec<_>>();
    let catalog = &evidence.catalog;
    crate::generate::derive_model(catalog, &mut manifest, &authored_sql, bases)
        .context("derive the statement relations")?;
    for warning in missing_paged_query_indexes(catalog, &manifest)? {
        eprintln!("warning: {warning}");
    }
    for (name, operation) in &manifest.custom_operations {
        if let Some(source) = &operation.changes_source {
            for warning in crate::changes::missing_indexes(catalog, name, source)? {
                eprintln!("warning: {warning}");
            }
        }
    }
    let mut verdicts = StatementTransactionality::default();
    let input = GenerationInput::new(catalog, &authored_sql, &verdicts);
    let corpus = crate::generate::sql_corpus(&input, &manifest)?;
    if let Some(url) = live {
        evidence.reads = crate::read_tables::ReadCatalog::load(url, &corpus).await?;
        let remaining = corpus
            .statements
            .iter()
            .filter(|(path, _)| !evidence.statements.contains_key(*path))
            .map(|(path, bytes)| AuthoredSql::new(path, bytes))
            .collect::<Vec<_>>();
        let described = build_database::describe_statements(url, &remaining).await?;
        for (path, description) in described {
            let sql = bytes_sha256(&corpus.statements[&path]);
            evidence.sql.insert(path.clone(), sql);
            evidence.statements.insert(path, description);
        }
    }
    ensure!(
        corpus.statements.keys().eq(evidence.statements.keys())
            && corpus.statements.keys().eq(evidence.sql.keys()),
        "describe cache has missing or extra statements; run wamn build --refresh-describe"
    );
    for (path, sql) in &corpus.statements {
        ensure!(
            evidence.sql[path] == bytes_sha256(sql),
            "stale describe entry for {path}; run wamn build --refresh-describe"
        );
    }
    verdicts.described = std::mem::take(&mut evidence.statements);
    let input = GenerationInput::new(catalog, &authored_sql, &verdicts)
        .with_output_paths(output, output)
        .with_authored_wit(wit);
    let mut package = crate::generate::generate_described(&input, &manifest, &corpus)?;
    evidence.statements = verdicts.described;
    let mut operations = package.take_operations();
    for (name, description) in &mut operations {
        let custom = manifest.custom_operations.get(name);
        let model = name
            .as_str()
            .split_once('.')
            .and_then(|(group, _)| manifest.models.get(group));
        if description.operation.type_ != OperationType::ScreenTopic
            && custom.is_none_or(|op| {
                op.connection
                    .as_ref()
                    .is_none_or(|c| c.as_str() == "postgres")
            })
        {
            description.operation.read_tables = evidence.reads.tables(
                catalog,
                &description.operation,
                model.filter(|_| custom.is_none()),
            );
        }
        for relation in &description.operation.relations {
            if CONTROL_OWNED_RELATION_TABLES.contains(&relation.table.as_str()) {
                eprintln!(
                    "warning: {name} references reserved control relation {}.{}",
                    relation.schema, relation.table
                );
            }
        }
    }
    manifest.compiled_operations = operations;
    let mut generated = expected_files(&package)?;
    let routes = generated
        .remove(Path::new(ATTACHMENTS).strip_prefix("generated")?)
        .context("generated routes")?;
    let declarations = generated
        .remove(Path::new(COMPONENTS).strip_prefix("generated")?)
        .context("generated components")?;
    manifest.deploy = Some(wamn_package::manifest::deploy::CompiledDeploy {
        routes: serde_json::from_slice(routes)?,
        declarations: serde_json::from_slice(declarations)?,
        components: BTreeMap::new(),
        base_packages: BTreeMap::new(),
    });
    let mut files = generated
        .into_iter()
        .map(|(path, bytes)| (path, bytes.to_vec()))
        .collect::<BTreeMap<_, _>>();
    let history = crate::history::render(root, &manifest, catalog).await?;
    let migrations = crate::history::migrations(root, &history).await?;
    let mut appended_history = false;
    for (relative, bytes) in &migrations {
        let path = root.join(relative);
        if !path.exists() {
            appended_history = true;
            if live.is_some() {
                fs::create_dir_all(path.parent().context("history directory")?)?;
                fs::write(path, bytes)?;
            }
        }
    }
    files.extend(migrations);
    Ok(Generated {
        manifest,
        files,
        evidence,
        appended_history,
    })
}

/// One warning for each allowed sort of a paged query without its
/// (field, tie-breaker) index. The catalog includes indexes from every applied
/// package migration.
fn missing_paged_query_indexes(
    catalog: &CatalogIr,
    manifest: &PackageManifest,
) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    for (model_name, model) in &manifest.models {
        let Some(query) = model
            .operations
            .get(&CrudAction::Query)
            .filter(|query| query.result == ResultClass::Page)
        else {
            continue;
        };
        let operation = canonical_operation_identity(
            &manifest.package,
            &wamn_package::local_operation::LocalOperation::try_from(format!(
                "{model_name}.query"
            ))?,
        )?;
        let table = catalog
            .table(model.schema.as_str(), model.table.as_str())
            .with_context(|| {
                format!(
                    "{operation} references unknown {}.{}",
                    model.schema, model.table
                )
            })?;
        let mut fields = BTreeSet::from([model.default_sort.field.as_str()]);
        if let Some(sort) = &query.sort {
            fields.extend(sort.fields.iter().map(String::as_str));
        }
        for field in fields {
            if field == ID_FIELD && crate::key::primary_key(table) == Some(field) {
                continue;
            }
            if table.indexes().iter().any(|index| {
                let [first, second] = index.columns() else {
                    return false;
                };
                index.unique_predicate().is_none()
                    && first.name() == field
                    && second.name() == ID_FIELD
                    && first.direction() == second.direction()
            }) {
                continue;
            }
            warnings.push(format!(
                "{operation} has no index on {}.{} ({field}, {ID_FIELD})",
                table.schema(),
                table.name(),
            ));
        }
    }
    Ok(warnings)
}

fn set_statement_paths(manifest: &mut AuthoredManifest) -> Result<()> {
    for (name, operation) in &mut manifest.custom_operations {
        let (group, local) = name
            .as_str()
            .split_once('.')
            .context("custom operation group and name")?;
        let directory = if operation.type_ == OperationType::Projection {
            "query"
        } else {
            "command"
        };
        for (name, statement) in &mut operation.statements {
            statement.path = format!("{directory}/{group}/{local}/{name}.sql");
        }
    }
    Ok(())
}

pub(crate) fn apply_statement_types(
    manifest: AuthoredManifest,
    descriptions: &BTreeMap<String, DescribedStatement>,
) -> Result<PackageManifest> {
    manifest.into_described(|operation, name, statement, request| {
        let path = &statement.path;
        let at = format!("{operation}.{name} ({path})");
        let described = descriptions
            .get(path)
            .with_context(|| format!("{at}: no SQLx description"))?;
        ensure!(
            statement.binds.len() == described.parameters.len(),
            "{at}: KCL has {} binds and SQLx describes {}",
            statement.binds.len(),
            described.parameters.len()
        );
        let mut parameters = Vec::with_capacity(statement.binds.len());
        for (bind, type_name) in statement.binds.into_iter().zip(&described.parameters) {
            let ty = postgres_type(type_name)
                .with_context(|| format!("{at}: unsupported bind type {type_name} for {bind}"))?;
            let mut fields = request
                .iter()
                .filter(|field| field.path.rsplit('.').next() == Some(bind.as_str()));
            let nullable = if let Some(field) = fields.next() {
                ensure!(
                    fields.next().is_none(),
                    "{at}: bind {bind} matches more than one WIT input field"
                );
                ensure!(
                    field.ty == ty,
                    "{at}: bind {bind} has WIT type {} and SQLx type {}",
                    field.ty.as_str(),
                    ty.as_str()
                );
                field.nullable
            } else {
                false
            };
            parameters.push(StaticSqlValueDeclaration { name: bind, ty, nullable });
        }
        let mut row = Vec::with_capacity(described.columns.len());
        for column in &described.columns {
            let (column_name, nullable) = column
                .contract()
                .with_context(|| format!("{at}: column {}", column.name))?;
            let ty = postgres_type(&column.type_name).with_context(|| {
                format!("{at}: unsupported result type {} for {column_name}", column.type_name)
            })?;
            let nullable = nullable.with_context(|| format!("{at}: SQLx cannot infer nullability. Add a ! or ? to the SQL alias for {column_name}"))?;
            let name = column_name.parse().with_context(|| format!("{at}: column {column_name}"))?;
            row.push(StaticSqlValueDeclaration { name, ty, nullable });
        }
        Ok(StaticSqlStatementDeclaration {
            path: statement.path,
            fetch: statement.fetch,
            parameters,
            row,
        })
    })
}

/// Migrate the verification database for the package and its bases. Apply the
/// base packages' migrations first, then the package's, then the history
/// tables of the relations the package keeps a log of.
async fn migrate(
    database_url: &str,
    package_root: &Path,
    manifest: &AuthoredManifest,
    bases: &[PackageManifest],
    output_root: &Path,
) -> Result<()> {
    let mut schemas = manifest
        .models
        .values()
        .map(|model| model.schema.to_string())
        .collect::<Vec<_>>();
    let mut base_directories = Vec::new();
    for base in bases {
        schemas.extend(base.models.values().map(|model| model.schema.to_string()));
        base_directories.push(package_output(output_root, &base.package.id));
    }
    schemas.sort();
    schemas.dedup();
    let directories = base_directories
        .iter()
        .map(PathBuf::as_path)
        .chain([package_root])
        .collect::<Vec<_>>();
    let history = manifest
        .models
        .values()
        .filter(|model| model.owner == manifest.package.id && model.log_retention().is_some())
        .map(|model| HistoryTable {
            schema: model.schema.as_str(),
            table: model.table.as_str(),
            sql: crate::history::history_table_sql(model),
        })
        .collect::<Vec<_>>();
    build_database::migrate(database_url, &schemas, &directories, &history).await
}

/// Write the build output: every generated file, the canonical `wamn.json`,
/// and the captured authored inputs.
fn write_outputs(
    package_output: &Path,
    canonical: &[u8],
    files: &BTreeMap<PathBuf, Vec<u8>>,
) -> Result<BTreeMap<PathBuf, Digest>> {
    let mut outputs = files
        .iter()
        .map(|(path, bytes)| (path.clone(), bytes.as_slice()))
        .collect::<BTreeMap<_, _>>();
    outputs.insert(PathBuf::from(COMPILED_MANIFEST_NAME), canonical);

    write_files(package_output, &outputs)?;
    Ok(outputs
        .into_iter()
        .map(|(path, bytes)| (path, bytes_sha256(bytes)))
        .collect())
}

#[cfg(test)]
mod returning_tests {
    use super::validate_returning;

    fn refuses(sql: &str) {
        let path = "command/adjust.sql";
        let error = validate_returning(path, sql.as_bytes())
            .unwrap_err()
            .to_string();
        assert!(error.starts_with(path));
        assert!(error.contains("RETURNING"));
    }

    #[test]
    fn refuses_old_column() {
        refuses("UPDATE item SET quantity = 2 RETURNING old.quantity");
    }

    #[test]
    fn refuses_new_column() {
        refuses("INSERT INTO item (quantity) VALUES (2) RETURNING new.quantity");
    }

    #[test]
    fn refuses_declared_returning_aliases() {
        refuses("UPDATE item SET quantity = 2 RETURNING WITH (OLD AS o, NEW AS n) o.quantity");
    }

    #[test]
    fn refuses_whole_old_row() {
        refuses("UPDATE item SET quantity = 2 RETURNING old, old.*");
        refuses("UPDATE item SET quantity = 2 RETURNING row_to_json(old)");
    }

    #[test]
    fn refuses_whole_new_row() {
        refuses("UPDATE item SET quantity = 2 RETURNING new, new.*");
        refuses("UPDATE item SET quantity = 2 RETURNING JSON_ARRAY(row_to_json(new))");
    }

    #[test]
    fn refuses_returning_inside_a_cte() {
        refuses("WITH changed AS (DELETE FROM item RETURNING old.quantity) SELECT * FROM changed");
    }

    #[test]
    fn refuses_old_alias_and_new_column_with_rename_guidance() {
        for sql in [
            "UPDATE item AS old SET quantity = 2 RETURNING old.quantity",
            "UPDATE item SET quantity = 2 RETURNING new",
        ] {
            let path = "command/adjust.sql";
            let error = validate_returning(path, sql.as_bytes())
                .unwrap_err()
                .to_string();
            assert!(error.starts_with(path));
            assert!(error.contains("Rename the alias or column"));
        }
    }

    #[test]
    fn allows_ordinary_returning() {
        validate_returning(
            "command/adjust.sql",
            b"UPDATE item AS old SET quantity = old.quantity + 1 RETURNING 'old', quantity AS new, (SELECT t.old FROM t)",
        ).unwrap();
    }
}
