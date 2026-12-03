use crate::config::*;
use colored::*;
use dotenvy::dotenv;
use spark::{
    Baseline, Context, Error, Hooks, Keywords, Lockfile, MissingPolicy, Options, OutputTarget,
    Template, UndoEntry, UndoLog, UpdateStatus,
};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
mod args;
mod config;
use args::{Cli, Commands};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}: {}", "error".red().bold(), e);
            ExitCode::FAILURE
        }
    }
}

fn run() -> spark::Result<()> {
    let args = Cli::parse_args();
    let config = Config::new(&args.config);
    config.ensure_default_exists(args.config == DEFAULT_CONFIG_PATH);
    dotenv().ok();
    let mut keywords = Keywords::init();
    keywords.extend(config.get_keywords());

    for pairs in &args.keywords {
        parse_from_pairs(pairs, &mut keywords)?;
    }

    // `--diff` and `--update` can run without a template argument (reading the
    // project's `.spark.lock`), so they are handled before the usual dispatch.
    if args.diff && args.command.is_none() {
        return run_diff(&args, &config, keywords);
    }
    if args.update && args.command.is_none() {
        return run_update(&args, &config, keywords);
    }

    match (&args.command, args.template.as_deref()) {
        (
            Some(Commands::Init {
                git,
                liquid,
                project_root,
                from_github,
            }),
            _,
        ) => run_init(*git, *liquid, project_root.clone(), from_github.clone()),
        (Some(Commands::List), _) => run_list(&config),
        (Some(Commands::Undo), _) => run_undo(&config),
        (None, Some(template)) => run_template(&args, &config, template, keywords),
        (None, None) => Err(Error::Custom(format!(
            "no template specified, see {}",
            "--help".bold().green()
        ))),
    }
}

/// Parses one `--from "k=v, k2=v2"` argument into the keyword map.
///
/// Entries are split on commas. A segment that contains no `=` is treated as
/// a continuation of the previous value, so `tags=a,b` yields `tags = "a,b"`.
fn parse_from_pairs(pairs: &str, keywords: &mut HashMap<String, String>) -> spark::Result<()> {
    let mut current: Option<(String, String)> = None;

    for segment in pairs.split(',') {
        match segment.split_once('=') {
            Some((key, value)) => {
                if let Some((k, v)) = current.take() {
                    keywords.insert(Keywords::from(&k, None), v);
                }
                let key = key.trim();
                if key.is_empty() {
                    return Err(Error::Custom(format!(
                        "invalid --from entry '{}': empty key",
                        segment.trim()
                    )));
                }
                current = Some((key.to_string(), value.trim().to_string()));
            }
            None => match current.as_mut() {
                Some((_, v)) => {
                    v.push(',');
                    v.push_str(segment.trim());
                }
                None => {
                    if segment.trim().is_empty() {
                        continue;
                    }
                    return Err(Error::Custom(format!(
                        "invalid --from entry '{}': expected KEY=VALUE",
                        segment.trim()
                    )));
                }
            },
        }
    }

    if let Some((k, v)) = current {
        keywords.insert(Keywords::from(&k, None), v);
    }
    Ok(())
}

fn run_init(
    git: bool,
    liquid: bool,
    project_root: Option<String>,
    from_github: Option<String>,
) -> spark::Result<()> {
    // Only emit an `[options]` table when at least one option was supplied, so a
    // plain `spark init` keeps producing a minimal template.
    let options = (git || liquid || project_root.is_some()).then(|| Options {
        git,
        use_liquid: liquid.then_some(true),
        json_data: None,
        project_root: project_root.unwrap_or_default(),
    });

    // Source the files from a cloned GitHub repo, or the current directory.
    // The `TempDir` guard must outlive the capture, so keep it bound.
    let (source, name, _clone_guard) = match from_github {
        Some(spec) => {
            let (dir, repo, guard) = clone_github(&spec)?;
            (dir, repo, Some(guard))
        }
        None => {
            let cwd = std::env::current_dir()?;
            let name = cwd
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| {
                    Error::Custom("cannot derive a template name from the current directory".into())
                })?
                .to_string();
            (cwd, name, None)
        }
    };

    let dest = format!("{name}.toml");
    eprintln!("{}: {}", "Creating Template".bold().green(), dest.yellow());
    Template::generate_from_with(&source, &dest, options)
}

/// Splits a `--from-github` spec into its `owner/repo` slug, optional ref, and
/// the repo name used for the generated template file. Accepts `owner/repo` or
/// `owner/repo@ref`; a trailing `.git` on the repo is tolerated.
fn parse_github_spec(spec: &str) -> spark::Result<(String, Option<String>, String)> {
    let (slug, reference) = match spec.split_once('@') {
        Some((s, r)) => (s.trim(), Some(r.trim().to_string())),
        None => (spec.trim(), None),
    };
    if reference.as_deref().is_some_and(str::is_empty) {
        return Err(Error::Custom(format!(
            "invalid --from-github '{spec}': empty ref after '@'"
        )));
    }

    let slug = slug.trim_end_matches('/');
    let (owner, repo) = slug.split_once('/').ok_or_else(|| {
        Error::Custom(format!(
            "invalid --from-github '{spec}': expected owner/repo"
        ))
    })?;
    let repo = repo.trim_end_matches(".git");
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return Err(Error::Custom(format!(
            "invalid --from-github '{spec}': expected owner/repo[@ref]"
        )));
    }

    Ok((format!("{owner}/{repo}"), reference, repo.to_string()))
}

/// A temporary directory that is removed when dropped. Keeps the clone off the
/// dependency list (std only) while still cleaning up on every exit path.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("spark-{}-{}", std::process::id(), nanos));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Shallow-clones a GitHub repo into a temporary directory and returns the
/// clone path, the repo name, and the `TempDir` guard (which deletes the clone
/// when dropped). The ref, when given, must be a branch or tag.
fn clone_github(spec: &str) -> spark::Result<(PathBuf, String, TempDir)> {
    let (slug, reference, name) = parse_github_spec(spec)?;
    let url = format!("https://github.com/{slug}.git");

    let tmp = TempDir::new()
        .map_err(|e| Error::Custom(format!("cannot create a temporary directory: {e}")))?;
    let dest = tmp.path().join("repo");

    eprintln!("{}: {}", "Cloning".bold().green(), url.yellow());
    let mut cmd = std::process::Command::new("git");
    cmd.args(["clone", "--depth", "1", "--quiet"]);
    if let Some(reference) = &reference {
        cmd.args(["--branch", reference]);
    }
    cmd.arg(&url).arg(&dest);

    let status = cmd
        .status()
        .map_err(|e| Error::Custom(format!("failed to run git (is it installed?): {e}")))?;
    if !status.success() {
        let what = reference
            .map(|r| format!("{slug}@{r}"))
            .unwrap_or_else(|| slug.clone());
        return Err(Error::Custom(format!(
            "git clone failed for '{what}' (check the repo/ref exists and is accessible)"
        )));
    }

    Ok((dest, name, tmp))
}

/// Returns the sorted template names (file stem) found in the templates dir,
/// each paired with its `[info]` summary when the file parses.
fn list_templates(config: &Config) -> spark::Result<Vec<(String, Option<String>)>> {
    let dir = Path::new(&config.templates_path);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let mut entries: Vec<(String, Option<String>)> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "toml"))
        .map(|p| {
            let name = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let summary = Template::from_file(&p)
                .ok()
                .and_then(|t| t.info.and_then(|i| i.description.or(i.name)));
            (name, summary)
        })
        .collect();
    entries.sort();
    Ok(entries)
}

fn run_list(config: &Config) -> spark::Result<()> {
    let templates = list_templates(config)?;
    if templates.is_empty() {
        eprintln!(
            "{} {}",
            "No templates found in".yellow(),
            config.templates_path.bold()
        );
        return Ok(());
    }
    eprintln!(
        "{}: {}\n",
        "Templates in".blue(),
        config.templates_path.bold()
    );
    for (name, summary) in templates {
        match summary {
            Some(desc) => println!("{}  {}", name.green().bold(), desc.dimmed()),
            None => println!("{}", name.green().bold()),
        }
    }
    Ok(())
}

/// Resolves `<name>` to a template file: a local path first, then the
/// templates directory next to the config file.
fn resolve_template_path(config: &Config, template: &str) -> spark::Result<PathBuf> {
    let mut name = template.to_string();
    if !name.ends_with(".toml") {
        name.push_str(".toml");
    }

    let local = PathBuf::from(&name);
    if local.is_file() {
        return Ok(local);
    }

    // Build with `/` rather than `Path::join` so the displayed path does not
    // mix separators on Windows (config paths are already normalised).
    let in_config = PathBuf::from(format!("{}/{}", config.templates_path, name));
    if in_config.is_file() {
        return Ok(in_config);
    }

    Err(Error::Custom(format!(
        "template '{}' not found (looked for '{}' and '{}')",
        template,
        local.display(),
        in_config.display()
    )))
}

fn run_template(
    args: &Cli,
    config: &Config,
    template: &str,
    keywords: HashMap<String, String>,
) -> spark::Result<()> {
    let template_path = resolve_template_path(config, template)?;
    let mut parsed_template = Template::from_file(&template_path)
        .map_err(|e| Error::Custom(format!("{}: {}", template_path.display(), e)))?;

    if !args.quiet {
        eprintln!(
            "\n{}: {}",
            "Using Template".blue(),
            template_path.display().to_string().magenta()
        );
        Template::show_info(&parsed_template);
    }

    let mut options = parsed_template.dump_options().unwrap_or_default();

    if let Some(json_path) = &args.json {
        let json_file = fs::read_to_string(json_path)
            .map_err(|e| Error::Custom(format!("{}: {}", json_path.display(), e)))?;
        let json_data = serde_json::from_str(&json_file)
            .map_err(|e| Error::Custom(format!("{}: {}", json_path.display(), e)))?;
        options.set_json(json_data);
    }

    if args.git {
        options.set_git(true);
        // Only fall back to prompting for a project name when the template
        // did not already define where the repository root lives.
        if options.project_root.trim().is_empty() {
            options.project_root = "{{$PROJECTNAME}}".to_string();
        }
    }

    if args.no_liquid {
        options.use_liquid = Some(false);
    } else if args.liquid {
        options.use_liquid = Some(true);
    }

    parsed_template.set_options(options);

    // Capture the keywords known before rendering. Anything that appears only
    // after rendering was supplied during this run — chiefly values entered at
    // an interactive `:read` prompt — which lets the lock record those answers
    // (see `collect_answers`).
    let before_render: HashMap<String, String> = keywords.clone();

    let mut context = Context::from(keywords)
        .force(args.force)
        .allow_outside(args.allow_outside);
    if args.strict {
        context = context.on_missing(MissingPolicy::Error);
    }
    // Hooks run arbitrary shell commands, so they are opt-in: without
    // `--run-hooks` a template's hooks are never executed.
    let hooks = parsed_template.hooks.clone();

    if args.dry_run {
        let rendered = parsed_template.render(&context)?;
        print_dry_run(
            &rendered,
            parsed_template.files.as_deref().unwrap_or_default(),
        );
        if let Some(hooks) = hooks.as_ref().filter(|h| !h.is_empty()) {
            print_hook_plan(hooks, args.run_hooks);
        }
        return Ok(());
    }

    let run_hooks = match hooks.as_ref().filter(|h| !h.is_empty()) {
        Some(hooks) if args.run_hooks => Some(hooks),
        Some(hooks) => {
            eprintln!(
                "{}: template defines {} hook(s); re-run with {} to execute them",
                "note".bold(),
                hooks.len(),
                "--run-hooks".bold().green()
            );
            None
        }
        None => None,
    };

    // Resolve the undo manifest path before `--output-dir` changes the cwd.
    // A relative `--config` would otherwise resolve against the output dir,
    // writing the manifest inside the generated project and leaving it where
    // `spark undo` (run from the original directory) cannot find it.
    let manifest = config.undo_manifest_path();

    // Template and JSON paths are already resolved, so it is safe to move into
    // the output directory now; relative [[files]] paths land there.
    if let Some(out) = &args.output_dir {
        fs::create_dir_all(out)
            .map_err(|e| Error::Custom(format!("cannot create '{}': {}", out.display(), e)))?;
        std::env::set_current_dir(out)
            .map_err(|e| Error::Custom(format!("cannot enter '{}': {}", out.display(), e)))?;
    }

    // Pre hooks run before anything is written so a failed check aborts cleanly.
    if let Some(hooks) = run_hooks {
        hooks.run_pre()?;
    }

    let (rendered, resolved_keywords, undo, project_root) =
        parsed_template.extract_with_undo_and_keywords(&context)?;

    // Record how to reverse this extraction so `spark undo` can roll it back.
    // A failure to write the manifest must not fail the generation itself.
    if !undo.is_empty() {
        match undo.save(&manifest) {
            Ok(()) => eprintln!(
                "{}: run {} to revert this",
                "undo".blue(),
                "spark undo".bold().green()
            ),
            Err(e) => eprintln!(
                "{}: could not record undo information: {}",
                "warning".yellow(),
                e
            ),
        }
    }

    // Record how this project was generated so `spark --diff` can re-render it
    // later without re-supplying the template and values. Written in the current
    // directory — the anchor every relative `[[files]]` path (often
    // `{{$PROJECTNAME}}/…`) is resolved against — so a later diff run from the
    // same place lines up. A failure here must not fail the generation.
    let lock = Lockfile::new(
        template,
        collect_answers(&args.keywords, &before_render, &resolved_keywords),
    );
    if let Err(e) = lock.save(Path::new(".")) {
        eprintln!(
            "{}: could not write {}: {}",
            "warning".yellow(),
            spark::LOCKFILE_NAME,
            e
        );
    }
    // Snapshot what the template produced so `spark --update` can later 3-way
    // merge template changes while preserving local edits.
    if let Err(e) = Baseline::new(rendered_baseline(&rendered)).save(Path::new(".")) {
        eprintln!(
            "{}: could not write {}: {}",
            "warning".yellow(),
            spark::BASELINE_NAME,
            e
        );
    }

    // Post hooks run after the files (and the undo manifest) are in place,
    // inside the generated project root when the template defines one (so
    // `cargo build`, `npm install`, … run in the project), falling back to the
    // current directory otherwise.
    if let Some(hooks) = run_hooks {
        let post_dir = project_root
            .as_deref()
            .map(Path::new)
            .filter(|p| p.is_dir());
        hooks.run_post(post_dir)?;
    }
    Ok(())
}

/// Builds the answers recorded in the lock: every value the user supplied for
/// this generation, so a later `spark --diff`/`--update` reproduces it without
/// re-typing or re-prompting.
///
/// Two sources are merged:
///
/// * Interactive answers — values entered at a `:read` prompt. These are
///   recovered by diffing the fully-resolved keyword map (`resolved`) against
///   the keywords known before rendering (`before`): a genuine prompt answer is
///   a key that only exists after rendering. Excluded are JSON-path lookups
///   (`{{$.…}}`, reproducible from `--json`), the `{{$NAME:read}}` dual-form
///   duplicate (the plain `{{$NAME}}` carries the same value), and the
///   template's own `INFO_*`/`OPTIONS_*` metadata. Env/config/builtin values
///   are already in `before`, so they never appear here.
/// * `--from` pairs — always recorded, and they win over anything above.
///
/// `{{$PROJECTNAME}}` is recorded only when it was answered at a prompt this run
/// (it is filled in place, so the "new key" rule above misses it); a value coming
/// from the environment is reproduced from there, like any other env value.
fn collect_answers(
    pairs: &[String],
    before: &HashMap<String, String>,
    resolved: &HashMap<String, String>,
) -> BTreeMap<String, String> {
    let mut answers: BTreeMap<String, String> = BTreeMap::new();

    // A key that only exists after rendering was supplied this run. The filters
    // drop tokens that are not user answers: the `{{$NAME:read}}` dual-form
    // duplicate (`:`), JSON-path lookups (`.`), and template metadata
    // (`INFO_*`/`OPTIONS_*`). A `:read` deliberately named to collide with one of
    // these would be dropped too, but such a name is unusable as a plain
    // placeholder anyway.
    for (key, value) in resolved {
        if before.contains_key(key) {
            continue;
        }
        let name = Keywords::strip(key);
        if name.contains(':') || name.contains('.') {
            continue;
        }
        if name.starts_with("INFO_") || name.starts_with("OPTIONS_") {
            continue;
        }
        answers.insert(name, value.clone());
    }

    // Recorded only when prompted this run: empty (or absent) before, non-empty
    // after. An environment-provided name is non-empty before, so it is skipped.
    let project = resolved
        .get("{{$PROJECTNAME}}")
        .map(String::as_str)
        .unwrap_or("");
    let was_preset = before
        .get("{{$PROJECTNAME}}")
        .map(String::as_str)
        .unwrap_or("");
    if !project.is_empty() && was_preset.is_empty() {
        answers.insert("PROJECTNAME".to_string(), project.to_string());
    }

    // `--from` values already parsed cleanly during setup, so parse errors are
    // ignored here. They are applied last so an explicit value always wins.
    let mut from: HashMap<String, String> = HashMap::new();
    for p in pairs {
        let _ = parse_from_pairs(p, &mut from);
    }
    for (k, v) in from {
        answers.insert(Keywords::strip(&k), v);
    }

    answers
}

/// Shows how a template's output differs from files already on disk, without
/// writing anything. The template and recorded answers are taken from
/// `.spark.lock` when absent on the command line, so `spark --diff` works from
/// inside a generated project. Explicit arguments always win over the lock.
fn run_diff(args: &Cli, config: &Config, keywords: HashMap<String, String>) -> spark::Result<()> {
    // Read-only: enter --output-dir when it exists so the lock and relative
    // paths resolve against the project, but never create it.
    if let Some(out) = &args.output_dir {
        if out.is_dir() {
            std::env::set_current_dir(out)
                .map_err(|e| Error::Custom(format!("cannot enter '{}': {}", out.display(), e)))?;
        }
    }

    let lock = Lockfile::load(Path::new("."))?;
    let (parsed_template, context, _before) = prepare_reuse(args, config, keywords, &lock, "diff")?;

    let diffs = parsed_template.diff(&context)?;
    print_diff(&diffs);
    Ok(())
}

/// Builds a baseline map (rendered target path → content) from rendered files.
fn rendered_baseline(rendered: &[spark::RenderedFile]) -> BTreeMap<String, String> {
    rendered
        .iter()
        .map(|f| (f.path.clone(), f.content.clone()))
        .collect()
}

/// Loads the template, options, and merged values shared by `--diff`/`--update`,
/// taking the template and recorded answers from `.spark.lock` when not supplied
/// on the command line. Returns the parsed template and the built context.
fn prepare_reuse(
    args: &Cli,
    config: &Config,
    mut keywords: HashMap<String, String>,
    lock: &Option<Lockfile>,
    action: &str,
) -> spark::Result<(Template, Context, HashMap<String, String>)> {
    let template = args
        .template
        .clone()
        .or_else(|| lock.as_ref().map(|l| l.template.clone()))
        .ok_or_else(|| {
            Error::Custom(format!(
                "no template given and no {} here; run `spark <template> --{}` or from a generated project",
                spark::LOCKFILE_NAME, action
            ))
        })?;

    // Recorded answers sit below the command line: apply them first, then
    // re-apply `--from` so an explicitly supplied value always wins.
    if let Some(lock) = lock {
        for (key, value) in &lock.answers {
            keywords.insert(Keywords::from(key, None), value.clone());
        }
        for pairs in &args.keywords {
            parse_from_pairs(pairs, &mut keywords)?;
        }
    }

    let template_path = resolve_template_path(config, &template)?;
    let mut parsed_template = Template::from_file(&template_path)
        .map_err(|e| Error::Custom(format!("{}: {}", template_path.display(), e)))?;

    let mut options = parsed_template.dump_options().unwrap_or_default();
    if let Some(json_path) = &args.json {
        let json_file = fs::read_to_string(json_path)
            .map_err(|e| Error::Custom(format!("{}: {}", json_path.display(), e)))?;
        let json_data = serde_json::from_str(&json_file)
            .map_err(|e| Error::Custom(format!("{}: {}", json_path.display(), e)))?;
        options.set_json(json_data);
    }
    if args.no_liquid {
        options.use_liquid = Some(false);
    } else if args.liquid {
        options.use_liquid = Some(true);
    }
    parsed_template.set_options(options);

    // Keywords known before rendering, so a caller can single out the values
    // entered at a prompt during this run (keys that appear only after rendering).
    let before: HashMap<String, String> = keywords.clone();

    let mut context = Context::from(keywords).allow_outside(args.allow_outside);
    if args.strict {
        context = context.on_missing(MissingPolicy::Error);
    }
    Ok((parsed_template, context, before))
}

/// Applies template changes to an existing project with a 3-way merge that
/// preserves local edits, writing conflict markers on a clash. The template and
/// recorded answers come from `.spark.lock` when absent on the command line, and
/// `.spark.base.json` provides the merge base. Records an undo manifest and
/// refreshes the baseline afterwards.
fn run_update(args: &Cli, config: &Config, keywords: HashMap<String, String>) -> spark::Result<()> {
    if let Some(out) = &args.output_dir {
        if out.is_dir() {
            std::env::set_current_dir(out)
                .map_err(|e| Error::Custom(format!("cannot enter '{}': {}", out.display(), e)))?;
        }
    }

    let lock = Lockfile::load(Path::new("."))?;
    let baseline = Baseline::load(Path::new("."))?.unwrap_or_default();
    let (parsed_template, context, before) =
        prepare_reuse(args, config, keywords, &lock, "update")?;

    // `update_with_keywords` renders once, returning the fresh output (the new
    // baseline) and the resolved keywords (including any value answered at a
    // prompt the updated template now requires), so we neither render again nor
    // lose those answers.
    let (updates, rendered, resolved) =
        parsed_template.update_with_keywords(&context, &baseline.files)?;

    let manifest = config.undo_manifest_path();
    let mut undo = UndoLog::new();
    let (mut created, mut merged, mut updated, mut conflicted, mut unchanged) = (0, 0, 0, 0, 0);
    let mut conflicts: Vec<String> = Vec::new();

    for update in &updates {
        match update.status {
            UpdateStatus::Skipped => continue,
            UpdateStatus::Unchanged => {
                unchanged += 1;
                continue;
            }
            _ => {}
        }

        let target = OutputTarget::from_path(&update.path);
        let Some(path) = target.expanded_path() else {
            continue;
        };
        // Snapshot the prior content so `spark undo` can reverse this update.
        let previous = fs::read_to_string(&path).ok();
        let abs = if path.is_absolute() {
            path.clone()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(&path))
                .unwrap_or_else(|_| path.clone())
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| Error::OutputWrite {
                    path: update.path.clone(),
                    message: e.to_string(),
                })?;
            }
        }
        fs::write(&path, &update.content).map_err(|e| Error::OutputWrite {
            path: update.path.clone(),
            message: e.to_string(),
        })?;
        undo.push(UndoEntry::new(abs, previous));

        match update.status {
            UpdateStatus::Created => {
                created += 1;
                println!("{} {}", "created:".green().bold(), update.path.bold());
            }
            UpdateStatus::Merged => {
                merged += 1;
                println!("{} {}", "merged:".cyan().bold(), update.path.bold());
            }
            UpdateStatus::Updated => {
                updated += 1;
                println!("{} {}", "updated:".blue().bold(), update.path.bold());
            }
            UpdateStatus::Conflict => {
                conflicted += 1;
                conflicts.push(update.path.clone());
                println!("{} {}", "conflict:".red().bold(), update.path.bold());
            }
            UpdateStatus::Unchanged | UpdateStatus::Skipped => {}
        }
    }

    if !undo.is_empty() {
        match undo.save(&manifest) {
            Ok(()) => eprintln!(
                "{}: run {} to revert this",
                "undo".blue(),
                "spark undo".bold().green()
            ),
            Err(e) => eprintln!(
                "{}: could not record undo information: {}",
                "warning".yellow(),
                e
            ),
        }
    }

    // Refresh the baseline to the template's current output (already rendered by
    // `update_with_keywords`, so we don't render again and re-prompt), so a later
    // update merges from this version rather than the original one.
    if let Err(e) = Baseline::new(rendered_baseline(&rendered)).save(Path::new(".")) {
        eprintln!(
            "{}: could not refresh {}: {}",
            "warning".yellow(),
            spark::BASELINE_NAME,
            e
        );
    }

    // Fold any value answered at a prompt during this update — a new `:read` the
    // updated template introduced — into the answers the lock already held, and
    // rewrite the lock only when they actually changed (or there was no lock yet),
    // so an up-to-date run neither churns the file nor bumps its recorded version.
    let mut answers = lock.as_ref().map(|l| l.answers.clone()).unwrap_or_default();
    answers.extend(collect_answers(&args.keywords, &before, &resolved));
    let answers_changed = match lock.as_ref() {
        Some(l) => l.answers != answers,
        None => true,
    };
    if answers_changed {
        let template_name = args
            .template
            .clone()
            .or_else(|| lock.as_ref().map(|l| l.template.clone()))
            .unwrap_or_default();
        if let Err(e) = Lockfile::new(template_name, answers).save(Path::new(".")) {
            eprintln!(
                "{}: could not refresh {}: {}",
                "warning".yellow(),
                spark::LOCKFILE_NAME,
                e
            );
        }
    }

    if created + merged + updated + conflicted == 0 {
        eprintln!("{}: already up to date", "update".blue());
    } else {
        eprintln!(
            "\n{}: {} merged, {} updated, {} created, {} conflict(s), {} up to date",
            "update".blue(),
            merged,
            updated,
            created,
            conflicted,
            unchanged
        );
        if !conflicts.is_empty() {
            eprintln!(
                "{}: resolve conflict markers in:\n  {}",
                "conflict".red().bold(),
                conflicts.join("\n  ")
            );
        }
    }
    Ok(())
}

/// Reverses the most recent extraction recorded in the undo manifest.
fn run_undo(config: &Config) -> spark::Result<()> {
    let manifest = config.undo_manifest_path();
    if !manifest.is_file() {
        return Err(Error::Custom(
            "nothing to undo (no template has been generated yet)".into(),
        ));
    }

    let log = UndoLog::load(&manifest)
        .map_err(|e| Error::Custom(format!("cannot read undo manifest: {e}")))?;
    let report = log.apply();

    for err in &report.errors {
        eprintln!("{}: {}", "warning".yellow(), err);
    }
    eprintln!(
        "{}: restored {}, removed {} file(s), {} dir(s)",
        "undo".blue(),
        report.restored,
        report.deleted,
        report.removed_dirs
    );

    // Consume the manifest so a second `undo` is a no-op rather than a replay.
    if let Err(e) = fs::remove_file(&manifest) {
        eprintln!(
            "{}: could not clear undo manifest: {}",
            "warning".yellow(),
            e
        );
    }
    Ok(())
}

/// Lists a template's hook commands for `--dry-run`, so they can be reviewed
/// before being trusted. Nothing is executed.
fn print_hook_plan(hooks: &Hooks, run_hooks: bool) {
    let note = if run_hooks {
        "hooks (not run in dry run)"
    } else {
        "hooks (skipped without --run-hooks)"
    };
    eprintln!("{}", note.yellow().bold());
    for cmd in &hooks.pre {
        eprintln!("  {} {}", "pre ".blue(), cmd);
    }
    for cmd in &hooks.post {
        eprintln!("  {} {}", "post".blue(), cmd);
    }
}

/// Removes `\x1b[…m` SGR escape sequences, so a formatted line can be inspected
/// by its plain text.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for d in chars.by_ref() {
                if d == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Prints the colored hunks of a before→after diff, dropping diffy's generic
/// `--- original` / `+++ modified` header (the file is already named above).
fn print_hunks(formatter: &diffy::PatchFormatter, before: &str, after: &str) {
    let patch = diffy::create_patch(before, after);
    let formatted = formatter.fmt_patch(&patch).to_string();
    for line in formatted.lines() {
        let plain = strip_ansi(line);
        if plain.starts_with("--- ") || plain.starts_with("+++ ") {
            continue;
        }
        // Drop the reset the suppressed header left dangling at a line start,
        // and any now-empty line it sat on.
        let line = line.strip_prefix("\x1b[0m").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        println!("{line}");
    }
    println!();
}

/// Prints a unified diff for every file the template would change, plus a
/// one-line summary. Read-only: this backs `--diff`, nothing is written.
fn print_diff(diffs: &[spark::FileDiff]) {
    use spark::DiffStatus;
    let formatter = diffy::PatchFormatter::new().with_color();
    let (mut modified, mut new, mut unchanged, mut skipped) = (0u32, 0u32, 0u32, 0u32);

    for d in diffs {
        match d.status {
            DiffStatus::Unchanged => unchanged += 1,
            DiffStatus::Skipped => skipped += 1,
            DiffStatus::New => {
                new += 1;
                println!("{} {}", "new:".green().bold(), d.path.bold());
                print_hunks(&formatter, &d.before, &d.after);
            }
            DiffStatus::Modified => {
                modified += 1;
                println!("{} {}", "modified:".yellow().bold(), d.path.bold());
                print_hunks(&formatter, &d.before, &d.after);
            }
        }
    }

    if modified == 0 && new == 0 {
        eprintln!("{}: up to date", "diff".blue());
    } else {
        let mut summary = format!("{modified} modified, {new} new, {unchanged} up to date");
        if skipped > 0 {
            summary.push_str(&format!(", {skipped} skipped"));
        }
        eprintln!("\n{}: {}", "diff".blue(), summary);
    }
}

/// Prints each rendered file as a `==> path` header followed by its content.
///
/// For non-overwrite entries the rendered content is the patch *fragment*
/// (what gets merged), not the final file, so the mode is shown alongside the
/// path to make that clear.
fn print_dry_run(rendered: &[spark::RenderedFile], sources: &[spark::File]) {
    eprintln!("{}", "dry run: nothing will be written".yellow().bold());
    for (idx, file) in rendered.iter().enumerate() {
        let mode = sources.get(idx).map(|s| s.mode()).unwrap_or_default();
        if mode == spark::FileMode::Overwrite {
            println!("{} {}", "==>".blue().bold(), file.path.bold());
        } else {
            println!(
                "{} {} {}",
                "==>".blue().bold(),
                file.path.bold(),
                format!("({mode:?} fragment)").yellow()
            );
        }
        println!("{}", file.content);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_spec_without_ref() {
        let (slug, reference, name) = parse_github_spec("pwnxpl0it/spark").unwrap();
        assert_eq!(slug, "pwnxpl0it/spark");
        assert_eq!(reference, None);
        assert_eq!(name, "spark");
    }

    #[test]
    fn github_spec_with_ref_and_dot_git() {
        let (slug, reference, name) = parse_github_spec("pwnxpl0it/spark.git@v2.0.1").unwrap();
        assert_eq!(slug, "pwnxpl0it/spark");
        assert_eq!(reference.as_deref(), Some("v2.0.1"));
        assert_eq!(name, "spark");
    }

    #[test]
    fn github_spec_rejects_missing_owner_or_repo() {
        assert!(parse_github_spec("justname").is_err());
        assert!(parse_github_spec("owner/").is_err());
        assert!(parse_github_spec("/repo").is_err());
        assert!(parse_github_spec("a/b/c").is_err());
        assert!(parse_github_spec("owner/repo@").is_err());
    }

    #[test]
    fn from_pairs_populate_keywords() {
        let mut k = HashMap::new();
        parse_from_pairs("PROJECTNAME=myapp, author=alice, version=1.0", &mut k).unwrap();
        assert_eq!(k.get("{{$PROJECTNAME}}").map(String::as_str), Some("myapp"));
        assert_eq!(k.get("{{$author}}").map(String::as_str), Some("alice"));
        assert_eq!(k.get("{{$version}}").map(String::as_str), Some("1.0"));
    }

    #[test]
    fn from_pairs_keep_commas_inside_values() {
        let mut k = HashMap::new();
        parse_from_pairs("tags=a, b,c, name=x", &mut k).unwrap();
        assert_eq!(k.get("{{$tags}}").map(String::as_str), Some("a,b,c"));
        assert_eq!(k.get("{{$name}}").map(String::as_str), Some("x"));

        let mut k = HashMap::new();
        parse_from_pairs("list=1,2,3", &mut k).unwrap();
        assert_eq!(k.get("{{$list}}").map(String::as_str), Some("1,2,3"));
    }

    #[test]
    fn from_pairs_reject_malformed_entries() {
        let mut k = HashMap::new();
        assert!(parse_from_pairs("novalue", &mut k).is_err());
        assert!(parse_from_pairs("=x", &mut k).is_err());
        assert!(k.is_empty());
    }

    fn map(items: &[(&str, &str)]) -> HashMap<String, String> {
        items
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn collect_answers_records_interactive_prompt_values() {
        // `{{$LICENSE}}` was typed at a `:read` prompt (new key after render, in
        // both its dual forms); `{{$AUTHOR}}` came from the environment (already
        // known before render). Only the prompt answer is recorded.
        let before = map(&[("{{$AUTHOR}}", "alice"), ("{{$HOME}}", "/home/alice")]);
        let resolved = map(&[
            ("{{$AUTHOR}}", "alice"),
            ("{{$HOME}}", "/home/alice"),
            ("{{$LICENSE:read}}", "MIT"),
            ("{{$LICENSE}}", "MIT"),
        ]);
        let answers = collect_answers(&[], &before, &resolved);
        assert_eq!(answers.get("LICENSE").map(String::as_str), Some("MIT"));
        assert!(!answers.contains_key("AUTHOR"));
        assert!(!answers.contains_key("LICENSE:read"));
    }

    #[test]
    fn collect_answers_pins_project_name_and_excludes_json_and_metadata() {
        // PROJECTNAME seeded empty by `Keywords::init`, then prompted to "billing".
        let before = map(&[("{{$PROJECTNAME}}", "")]);
        let resolved = map(&[
            ("{{$PROJECTNAME}}", "billing"),
            ("{{$.user.name}}", "from-json"),
            ("{{$INFO_NAME}}", "service"),
            ("{{$OPTIONS_GIT}}", "true"),
        ]);
        let answers = collect_answers(&[], &before, &resolved);
        assert_eq!(
            answers.get("PROJECTNAME").map(String::as_str),
            Some("billing")
        );
        assert!(!answers.contains_key(".user.name"));
        assert!(!answers.contains_key("INFO_NAME"));
        assert!(!answers.contains_key("OPTIONS_GIT"));
    }

    #[test]
    fn collect_answers_skips_project_name_from_environment() {
        // Non-empty before rendering (e.g. exported in the environment): it is
        // reproduced from that source, not written into the lock.
        let before = map(&[("{{$PROJECTNAME}}", "from-env")]);
        let resolved = map(&[("{{$PROJECTNAME}}", "from-env")]);
        let answers = collect_answers(&[], &before, &resolved);
        assert!(!answers.contains_key("PROJECTNAME"));
    }

    #[test]
    fn collect_answers_from_pairs_win_over_recovered() {
        let before = map(&[]);
        let resolved = map(&[("{{$NAME}}", "prompted")]);
        let answers = collect_answers(&["NAME=explicit".to_string()], &before, &resolved);
        assert_eq!(answers.get("NAME").map(String::as_str), Some("explicit"));
    }

    #[test]
    fn resolve_template_prefers_local_then_config_dir() {
        let dir_tmp = tempfile::tempdir().unwrap();
        let dir = dir_tmp.path().to_path_buf();
        fs::create_dir_all(dir.join("templates")).unwrap();
        fs::write(dir.join("templates/demo.toml"), "").unwrap();
        let config = Config::new(&dir.join("config.toml").to_string_lossy());

        let found = resolve_template_path(&config, "demo").unwrap();
        assert_eq!(found, dir.join("templates/demo.toml"));

        let err = resolve_template_path(&config, "missing").unwrap_err();
        assert!(err.to_string().contains("not found"));
    }

    #[test]
    fn list_templates_reads_toml_files_sorted_with_descriptions() {
        let dir_tmp = tempfile::tempdir().unwrap();
        let dir = dir_tmp.path().to_path_buf();
        fs::create_dir_all(dir.join("templates")).unwrap();
        fs::write(
            dir.join("templates/zeta.toml"),
            "[info]\ndescription='last one'\n[[files]]\npath='a'\ncontent='b'",
        )
        .unwrap();
        fs::write(
            dir.join("templates/alpha.toml"),
            "[[files]]\npath='a'\ncontent='b'",
        )
        .unwrap();
        fs::write(dir.join("templates/notes.txt"), "ignored").unwrap();
        let config = Config::new(&dir.join("config.toml").to_string_lossy());

        let listed = list_templates(&config).unwrap();
        assert_eq!(
            listed,
            vec![
                ("alpha".to_string(), None),
                ("zeta".to_string(), Some("last one".to_string()))
            ]
        );

        let missing = Config::new("/nonexistent/spark/config.toml");
        assert!(list_templates(&missing).unwrap().is_empty());
    }
}
