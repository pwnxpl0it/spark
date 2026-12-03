# Command reference

```text
spark [TEMPLATE] [OPTIONS]
spark <SUBCOMMAND> [OPTIONS]
```

Run a template by name (looked up in the templates directory) or by path. With
no template and no subcommand, Spark prints help.

## Subcommands

| Command | Description |
|---|---|
| `spark <template>` | Generate from a template. |
| `spark list` | List templates in the templates directory, with their descriptions. |
| `spark init` | Build a template from the current directory's files. See [Creating templates](creating.md). |
| `spark undo` | Reverse the most recent generation. See [Undo](undo.md). |

`spark new` is not a subcommand — `new` is the starter template Spark writes to
your templates directory on first run, so `spark new` generates from it.

## Options

These apply when generating from a template.

| Flag | Description |
|---|---|
| `-o, --output-dir <DIR>` | Generate into `DIR` (created if needed). |
| `-n, --dry-run` | Show what would be produced; write nothing. |
| `--diff` | Show how the template's output differs from files already on disk; write nothing. |
| `--update` | Apply template changes to an existing project with a 3-way merge that keeps local edits. |
| `-f, --force` | Overwrite existing files without asking. |
| `--from <K=V,...>` | Supply placeholder values. Repeatable. |
| `--json <FILE>` | Load JSON data for `{{$.…}}` lookups. |
| `--git` | Initialize a Git repository, regardless of template options. |
| `--liquid` / `--no-liquid` | Force Liquid rendering on or off for this run. |
| `--strict` | Abort on an unresolved placeholder instead of warning. |
| `--allow-outside` | Permit destinations that escape the working directory. |
| `--run-hooks` | Execute the template's `pre`/`post` hooks. |
| `-c, --config <FILE>` | Use a specific config file. Works after subcommands too. |
| `-q, --quiet` | Reduce output. |

Every failure is printed as `error: …` and exits non-zero.

## Output directory

Files are created relative to the current directory by default. Point Spark
elsewhere with `-o`/`--output-dir`; the directory is created if needed and
relative `[[files]]` paths resolve from it. The template name and `--json` path
are still looked up relative to where you ran the command.

```sh
spark python -o ~/projects/new_app
```

## Dry run

See what a template would produce without touching the filesystem, the
clipboard, or git:

```sh
spark template --dry-run      # or -n
```

Each file is printed as a `==> path` header followed by its rendered content.
A dry run also lists any hook commands without executing them.

## Diffing against an existing project

When a template changes, projects generated from it drift out of date. `--diff`
re-renders the template with the given values and shows, as a unified diff, how
each file would change against what is already on disk — without writing
anything:

```sh
spark service --from "PROJECTNAME=billing" --diff
spark --diff                                   # from a generated project: reads .spark.lock
```

Each file is reported as **new**, **modified**, or up to date; non-filesystem
targets (`stdout://`, `clipboard://`, …) are skipped. Write modes are honored, so
the diff reflects the actual result of applying the template now.

### The lock file

Every generation writes a `.spark.lock` in the directory it ran from, recording
the template name and the values you supplied:

```toml
template = "service"
spark_version = "3.0.0"

[answers]
PROJECTNAME = "billing"
```

So `spark --diff` with no template re-renders using the recorded template and
answers — run it from where you generated the project and you see its drift
without retyping anything. Explicitly passed values (`--from`, `--json`,
environment, config) override the recorded ones.

The lock records every value you supplied for that generation: `--from` pairs,
anything you typed at an interactive `{{$NAME:read}}` prompt, and the project name
when you entered it at the prompt. Values that come from the environment, the
config file, or a `--json` file are not written to the lock — they are reproduced
from those sources on the next run.

Generation also writes a `.spark.base.json` snapshot of exactly what the
template produced — the common ancestor used by `spark --update`.

## Updating a project

When a template improves, `spark --update` applies the change to an already
generated project **without discarding your local edits**. For each file it runs
a 3-way merge of three versions — the baseline (`.spark.base.json`), the file on
disk, and what the template produces now:

```sh
spark --update          # from a generated project: reads .spark.lock + .spark.base.json
spark svc --update --from "PROJECTNAME=api"
```

- A file only the template changed is updated; a file only you changed keeps your
  edit; a file both changed merges when the edits don't overlap.
- When they do overlap, the file is written with **conflict markers**
  (`<<<<<<< ours` … `>>>>>>> theirs`, your version first) and reported so you can
  resolve it.
- Missing files are created; non-overwrite write modes (`append`, `patch`, …) are
  re-applied against the current file.

Preview first with `spark --diff`. Every update records an undo manifest, so
`spark undo` reverses it, and refreshes the baseline to the template's new output
so the next update merges from there. If the updated template introduces a new
prompt (a new `{{$X:read}}`), you are asked for it once and the answer is written
to the lock, so later runs reuse it instead of asking again.

Library callers get the structured form from `Template::diff`, which returns a
`Vec<FileDiff>` (each with `before`/`after` content and a `status`); `FileDiff::unified`
renders one entry as a unified diff.

## Existing files

Spark checks every destination before writing anything. If a file already exists
it asks before overwriting, and refuses in non-interactive use. Pass
`--force`/`-f` to overwrite without asking:

```sh
spark template --force
```

This guard applies to overwrite-mode entries only. [Patch modes](../templates/write-modes.md)
are meant to edit existing files, so they skip the check and merge instead.
Library callers use `Context::force(true)`; otherwise `extract_with_context`
returns `Error::FileExists`.

## Writing outside the working directory

Destinations that can escape the working directory are refused before anything
is written, so a template you did not author cannot quietly write to `~/.bashrc`
or `/etc`. A path is rejected when, after `~`/`$VAR` expansion, it is **absolute**
or contains a `..` component — in every write mode, including the patch modes.

Pass `--allow-outside` (or `Context::allow_outside(true)`) to permit absolute and
`..` destinations. Do this only for templates you trust, since it lets a template
write anywhere you can.
