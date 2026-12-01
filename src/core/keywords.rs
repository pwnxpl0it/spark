use crate::Keywords;
use chrono::{Datelike, Local, Utc};
use regex::Regex;
use std::sync::OnceLock;
use std::{collections::HashMap, env};

impl Keywords {
    pub fn from(name: &str, function: Option<&str>) -> String {
        if let Some(func) = function {
            format!("{{{{${}:{}}}}}", name, func)
        } else {
            format!("{{{{${}}}}}", name)
        }
    }

    pub fn strip(keyword: &str) -> String {
        keyword
            .trim_matches(|c| c == '{' || c == '$' || c == '}')
            .to_string()
    }

    pub fn init() -> HashMap<String, String> {
        let mut keywords = HashMap::new();

        // Windows has no `HOME`; `USERPROFILE` is the equivalent.
        if let Ok(home) = env::var("HOME").or_else(|_| env::var("USERPROFILE")) {
            keywords.insert(Self::from("HOME", None), home);
        }

        keywords.insert(Self::from("PROJECTNAME", None), String::new());

        if let Ok(current_dir) = env::current_dir() {
            if let Some(dir_name) = current_dir.file_name().and_then(|n| n.to_str()) {
                keywords.insert(Self::from("CURRENTDIR", None), dir_name.to_string());
            }
        }

        keywords.insert(Self::from("NOW_UTC", None), Utc::now().to_string());
        keywords.insert(Self::from("NOW", None), Local::now().to_string());
        keywords.insert(Self::from("YYYY", None), Local::now().year().to_string());
        keywords.insert(
            Self::from("YY", None),
            Local::now().format("%y").to_string(),
        );
        keywords.insert(Self::from("MM", None), Local::now().month().to_string());
        keywords.insert(Self::from("DD", None), Local::now().day().to_string());

        // The exact invocation, rebuilt as a copy-pasteable shell command, so a
        // generated file can record how it was produced. Inserted before the
        // environment pass, so an env var, config keyword, or `--from` of the
        // same name overrides it.
        keywords.insert(
            Self::from("SPARK_COMMAND", None),
            Self::command_line(env::args()),
        );

        for (key, value) in env::vars() {
            keywords.insert(Self::from(&key, None), value);
        }

        keywords
    }

    /// Shell-quotes a single argument so a rebuilt command line round-trips.
    /// Arguments made only of safe characters are left bare; anything else is
    /// wrapped in single quotes, with embedded single quotes escaped.
    fn shell_quote(arg: &str) -> String {
        const SAFE: &str = "-_./=:@,+%";
        if !arg.is_empty()
            && arg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || SAFE.contains(c))
        {
            arg.to_string()
        } else {
            format!("'{}'", arg.replace('\'', r"'\''"))
        }
    }

    /// Rebuilds a process invocation as a copy-pasteable shell command: the
    /// program is reduced to its file name (e.g. `spark`) and every argument is
    /// shell-quoted via [`Self::shell_quote`].
    fn command_line<I: IntoIterator<Item = String>>(args: I) -> String {
        let mut parts = args.into_iter();
        let mut out = Vec::new();
        if let Some(prog) = parts.next() {
            let name = std::path::Path::new(&prog)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(prog.as_str());
            out.push(Self::shell_quote(name));
        }
        out.extend(parts.map(|a| Self::shell_quote(&a)));
        out.join(" ")
    }

    /// Compiled `{{$...}}` matcher, built once per process.
    pub fn regex() -> &'static Regex {
        static RE: OnceLock<Regex> = OnceLock::new();
        RE.get_or_init(|| Regex::new(crate::templates::KEYWORDS_REGEX).expect("valid regex"))
    }

    /// Prefix of an escaped placeholder. `{{$$NAME}}` renders as the literal
    /// text `{{$NAME}}` and is never resolved or substituted.
    pub const ESCAPE_PREFIX: &'static str = "{{$$";

    /// Returns `true` if `token` is an escaped placeholder (`{{$$...}}`).
    pub fn is_escaped(token: &str) -> bool {
        token.starts_with(Self::ESCAPE_PREFIX)
    }

    /// Turns every `{{$` in `data` into `{{$$` so the text survives rendering
    /// unchanged. Used by `spark init` when capturing existing files.
    pub fn escape(data: &str) -> String {
        data.replace("{{$", Self::ESCAPE_PREFIX)
    }

    /// Turns every `{{$$` back into `{{$`. Run once, after all substitution.
    pub fn unescape(data: &str) -> String {
        data.replace(Self::ESCAPE_PREFIX, "{{$")
    }

    /// Replaces every `{{$...}}` token in `data` with its value from `keywords`
    /// in a single pass. Tokens without a value and escaped tokens are left
    /// untouched.
    pub fn replace_keywords(keywords: &HashMap<String, String>, data: &str) -> String {
        Self::regex()
            .replace_all(data, |caps: &regex::Captures| {
                let token = &caps[0];
                if Self::is_escaped(token) {
                    return token.to_string();
                }
                keywords
                    .get(token)
                    .cloned()
                    .unwrap_or_else(|| token.to_string())
            })
            .into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::Keywords;
    use std::collections::HashMap;

    #[test]
    fn from_without_function() {
        assert_eq!(Keywords::from("TEST", None), "{{$TEST}}");
    }

    #[test]
    fn from_with_function() {
        assert_eq!(Keywords::from("USER", Some("read")), "{{$USER:read}}");
    }

    #[test]
    fn strip_removes_keyword_delimiters() {
        assert_eq!(Keywords::strip("{{$TEST}}"), "TEST");
        assert_eq!(Keywords::strip("{{$USER:read}}"), "USER:read");
    }

    #[test]
    fn init_includes_builtin_keywords() {
        let keywords = Keywords::init();
        assert!(keywords.contains_key("{{$PROJECTNAME}}"));
        assert!(keywords.contains_key("{{$NOW}}"));
        assert!(keywords.contains_key("{{$YYYY}}"));
        assert!(keywords.contains_key("{{$MM}}"));
        assert!(keywords.contains_key("{{$DD}}"));
        if std::env::var("HOME").is_ok() || std::env::var("USERPROFILE").is_ok() {
            assert!(keywords.contains_key("{{$HOME}}"));
        }
    }

    #[test]
    fn init_includes_spark_command() {
        let keywords = Keywords::init();
        assert!(keywords.contains_key("{{$SPARK_COMMAND}}"));
    }

    #[test]
    fn command_line_normalizes_program_and_quotes_args() {
        let args = vec![
            "/home/me/.cargo/bin/spark".to_string(),
            "service.toml".to_string(),
            "--from".to_string(),
            "PROJECTNAME=billing-api,AUTHOR=Mohamed Tarek".to_string(),
        ];
        assert_eq!(
            Keywords::command_line(args),
            "spark service.toml --from 'PROJECTNAME=billing-api,AUTHOR=Mohamed Tarek'"
        );
    }

    #[test]
    fn command_line_leaves_simple_args_bare() {
        let args = vec![
            "spark".to_string(),
            "mytemplate".to_string(),
            "-o".to_string(),
            "out".to_string(),
        ];
        assert_eq!(Keywords::command_line(args), "spark mytemplate -o out");
    }

    #[test]
    fn command_line_escapes_embedded_single_quotes() {
        let args = vec!["spark".to_string(), "it's here".to_string()];
        assert_eq!(Keywords::command_line(args), r"spark 'it'\''s here'");
    }

    #[test]
    fn replace_keywords_substitutes_all_matches() {
        let mut map = HashMap::new();
        map.insert("{{$NAME}}".to_string(), "spark".to_string());
        map.insert("{{$AUTHOR}}".to_string(), "pwnxpl0it".to_string());

        let result =
            Keywords::replace_keywords(&map, "Project {{$NAME}} by {{$AUTHOR}} ({{$NAME}})");
        assert_eq!(result, "Project spark by pwnxpl0it (spark)");
    }

    #[test]
    fn replace_keywords_leaves_unknown_placeholders() {
        let map = HashMap::new();
        let input = "Hello {{$MISSING}}";
        assert_eq!(Keywords::replace_keywords(&map, input), input);
    }

    #[test]
    fn replace_keywords_is_single_pass() {
        // A value that itself looks like a placeholder must not be re-expanded.
        let mut map = HashMap::new();
        map.insert("{{$A}}".to_string(), "{{$B}}".to_string());
        map.insert("{{$B}}".to_string(), "leaked".to_string());
        assert_eq!(Keywords::replace_keywords(&map, "{{$A}}"), "{{$B}}");
    }

    #[test]
    fn escaped_tokens_are_not_replaced_and_unescape_restores_them() {
        let mut map = HashMap::new();
        map.insert("{{$NAME}}".to_string(), "spark".to_string());
        let out = Keywords::replace_keywords(&map, "{{$NAME}} {{$$NAME}}");
        assert_eq!(out, "spark {{$$NAME}}");
        assert_eq!(Keywords::unescape(&out), "spark {{$NAME}}");
        assert_eq!(Keywords::escape("a {{$X}} b"), "a {{$$X}} b");
    }
}
