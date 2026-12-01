# Placeholders and functions

A placeholder is `{{$NAME}}`. Spark resolves it from a value you supply (see
[Supplying values](values.md)), from one of the built-ins below, or by running a
function.

## Built-in placeholders

These are always available unless you override them:

| Placeholder | Value | Example |
|---|---|---|
| `PROJECTNAME` | Prompts for the project name (reused everywhere). | |
| `CURRENTDIR` | Current directory name. | `pwd=/foo/bar` → `bar` |
| `HOME` | Home directory. | `/home/user` |
| `YYYY` | Year, four digits. | `2026` |
| `YY` | Year, two digits. | `26` |
| `MM` | Month. | `2` |
| `DD` | Day. | `24` |
| `NOW` | Local date and time. | `2026-02-23 22:22:38.151 +00:00` |
| `NOW_UTC` | Date and time in UTC. | `2026-02-23 22:21:17.897 UTC` |
| `SPARK_COMMAND` | The exact invocation, rebuilt as a copy-pasteable command. | `spark service --from 'PROJECTNAME=billing'` |

`PROJECTNAME` is special: it is resolved the first time any file, path, or
`project_root` references it, and the answer is reused for the whole run.

`SPARK_COMMAND` lets a generated project record how it was made — drop it in the
README so starting a sibling project later is a copy-paste, not a dig through
shell history:

```toml
[[files]]
path = "{{$PROJECTNAME}}/README.md"
content = """
# {{$PROJECTNAME}}

Scaffolded with:

    {{$SPARK_COMMAND}}
"""
```

The program name is normalized to `spark` and every argument is shell-quoted, so
the line runs as-is. Because it is a built-in, an environment variable, config
keyword, or `--from` of the same name overrides it. The value reflects the
current process, so library embedders see their own command line.

## Functions

A function runs when you write `{{$NAME:FUNCTION}}`.

| Function | Description | Example |
|---|---|---|
| `read` | Prompt for a value on stdin. | `{{$VAR:read}}` |
| `read("Label")` | Prompt with a custom label instead of the variable name. | `{{$VAR:read("Project name")}}` |

```toml
[[files]]
path = "example.txt"
content = """
User input: {{$USER_INPUT:read}}
"""
```

A `:read` value is resolved once and reused: if file 1 prompts for
`{{$TOKEN:read}}`, file 2's `{{$TOKEN}}` gets the same answer. A value already
supplied another way (environment variable, config keyword, `--from`, or JSON)
satisfies the `:read` without prompting.

> Because environment variables are placeholders, an exported variable silently
> satisfies a `:read` of the same name. See [Supplying values](values.md).
