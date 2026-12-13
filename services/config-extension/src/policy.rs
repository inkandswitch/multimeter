//! The rules a project's pipeline must follow, and the normalised JSON that
//! Woodpecker actually runs.
//!
//! Projects keep `.woodpecker/*.yaml`; this module decides whether a file is
//! allowed and rewrites it so Woodpecker runs exactly what was checked:
//!
//! - **Strict YAML.** One document, no anchors, aliases or tags, string keys.
//!   Our parser and Woodpecker's would otherwise be free to disagree.
//! - **Allowlisted structure.** Only known keys. Every step uses the
//!   `multimeter` step shell; no plugins, services, custom clone, secrets,
//!   privileged options, or environment variables that steer the agent or the
//!   step shell (`CI_*`, proxies, `PATH`, ...). Labels are forced to the
//!   bench lane.
//! - **No substitution surprises.** Woodpecker substitutes `${VAR}` in the
//!   config text after we check it. Every `$` is escaped (`$$`) except
//!   `${VAR}` for a few repo-level variables inside `when:` conditions, whose
//!   values a pull request can't choose.
//! - **Caps** on steps, commands and string length.
//!
//! The output is JSON (valid YAML), so Woodpecker parses our interpretation.

use serde_json::{Map, Value};
use thiserror::Error;
use yaml_rust2::{
    parser::{Event, MarkedEventReceiver, Parser},
    scanner::Marker,
    Yaml, YamlLoader,
};

/// The step shell every step must use (see nix/multimeter-step-shell.sh).
pub const STEP_SHELL: &str = "multimeter";

/// The agent lane every workflow runs on.
pub const LANE: &str = "bench";

pub const MAX_STEPS: usize = 50;
pub const MAX_COMMANDS: usize = 200;
pub const MAX_STRING: usize = 16 * 1024;

const TOP_KEYS: &[&str] = &["depends_on", "labels", "runs_on", "skip_clone", "steps", "when"];
const STEP_KEYS: &[&str] = &["commands", "depends_on", "environment", "failure", "image", "name", "when"];
const WHEN_KEYS: &[&str] = &["branch", "cron", "evaluate", "event", "instance", "path", "ref", "repo", "status"];

/// Variables that may be substituted (only in `when:`). Their values come
/// from the repo's settings, not from anything a pull request controls.
const SUBSTITUTABLE: &[&str] = &["CI_REPO", "CI_REPO_DEFAULT_BRANCH", "CI_REPO_NAME", "CI_REPO_OWNER"];

/// Exact environment names a pipeline may not set.
const DENIED_ENV: &[&str] = &["BASH_ENV", "ENV", "HOME", "IFS", "MULTIMETER_STEP_NS", "PATH", "SHELL", "SHELLOPTS"];

/// Environment name prefixes a pipeline may not set (compared upper-cased).
const DENIED_ENV_PREFIXES: &[&str] = &["CI_", "DRONE_", "GIT_", "LD_", "WOODPECKER"];

/// Parse one pipeline file and return its normalised JSON, or why it's refused.
pub fn normalise(yaml: &str) -> Result<Value, PolicyError> {
    if yaml.len() > 64 * 1024 {
        return Err(PolicyError::TooLarge);
    }
    reject_yaml_features(yaml)?;
    let docs = YamlLoader::load_from_str(yaml).map_err(|e| PolicyError::Yaml(e.to_string()))?;
    let [doc] = docs.as_slice() else {
        return Err(PolicyError::Documents(docs.len()));
    };
    let value = to_json(doc)?;
    reject_dollar_keys(&value)?;
    normalise_workflow(value)
}

/// `$` is escaped in values, but Woodpecker substitutes the whole config
/// text, keys included. No pipeline needs `$` in a key, so none may have one.
fn reject_dollar_keys(value: &Value) -> Result<(), PolicyError> {
    match value {
        Value::Object(map) => map.iter().try_for_each(|(key, value)| {
            if key.contains('$') {
                return Err(PolicyError::DollarKey(key.clone()));
            }
            reject_dollar_keys(value)
        }),
        Value::Array(items) => items.iter().try_for_each(reject_dollar_keys),
        _ => Ok(()),
    }
}

/// One document; no anchors, aliases or tags.
fn reject_yaml_features(yaml: &str) -> Result<(), PolicyError> {
    struct Strict {
        documents: usize,
        problem: Option<PolicyError>,
    }

    impl MarkedEventReceiver for Strict {
        fn on_event(&mut self, event: Event, _mark: Marker) {
            let problem = match event {
                Event::DocumentStart => {
                    self.documents += 1;
                    None
                }
                Event::Alias(_) => Some(PolicyError::YamlFeature("aliases")),
                Event::Scalar(_, _, anchor, tag)
                | Event::SequenceStart(anchor, tag)
                | Event::MappingStart(anchor, tag) => {
                    if anchor != 0 {
                        Some(PolicyError::YamlFeature("anchors"))
                    } else if tag.is_some() {
                        Some(PolicyError::YamlFeature("tags"))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if self.problem.is_none() {
                self.problem = problem;
            }
        }
    }

    let mut strict = Strict { documents: 0, problem: None };
    Parser::new_from_str(yaml)
        .load(&mut strict, true)
        .map_err(|e| PolicyError::Yaml(e.to_string()))?;
    match strict.problem {
        Some(problem) => Err(problem),
        None if strict.documents != 1 => Err(PolicyError::Documents(strict.documents)),
        None => Ok(()),
    }
}

fn to_json(yaml: &Yaml) -> Result<Value, PolicyError> {
    Ok(match yaml {
        Yaml::String(s) => Value::String(s.clone()),
        Yaml::Integer(i) => Value::from(*i),
        Yaml::Real(r) => r
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| PolicyError::Yaml(format!("bad number {r}")))?,
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Null => Value::Null,
        Yaml::Array(items) => Value::Array(items.iter().map(to_json).collect::<Result<_, _>>()?),
        Yaml::Hash(hash) => {
            let mut map = Map::new();
            for (k, v) in hash {
                let Yaml::String(key) = k else {
                    return Err(PolicyError::Yaml("non-string key".into()));
                };
                map.insert(key.clone(), to_json(v)?);
            }
            Value::Object(map)
        }
        Yaml::Alias(_) | Yaml::BadValue => return Err(PolicyError::YamlFeature("aliases")),
    })
}

fn normalise_workflow(value: Value) -> Result<Value, PolicyError> {
    let Value::Object(mut top) = value else {
        return Err(PolicyError::Shape("the file must be a mapping".into()));
    };
    only_keys(&top, TOP_KEYS, "workflow")?;

    match top.remove("labels") {
        None => {}
        Some(Value::Object(labels)) if labels.len() == 1 && labels.get("lane") == Some(&Value::from(LANE)) => {}
        Some(_) => return Err(PolicyError::Shape(format!("labels may only be `lane: {LANE}`"))),
    }

    let mut out = Map::new();
    out.insert("labels".into(), serde_json::json!({ "lane": LANE }));

    if let Some(when) = top.remove("when") {
        out.insert("when".into(), check_when(when)?);
    }
    if let Some(skip) = top.remove("skip_clone") {
        if !skip.is_boolean() {
            return Err(PolicyError::Shape("skip_clone must be true or false".into()));
        }
        out.insert("skip_clone".into(), skip);
    }
    if let Some(deps) = top.remove("depends_on") {
        out.insert("depends_on".into(), escape(string_list(deps, "depends_on")?));
    }
    if let Some(runs_on) = top.remove("runs_on") {
        out.insert("runs_on".into(), escape(string_list(runs_on, "runs_on")?));
    }

    let steps = match top.remove("steps") {
        Some(Value::Array(steps)) => steps,
        // Map form: `steps: { name: {...} }`.
        Some(Value::Object(steps)) => steps
            .into_iter()
            .map(|(name, step)| match step {
                Value::Object(mut s) => {
                    s.entry("name").or_insert(Value::String(name));
                    Ok(Value::Object(s))
                }
                _ => Err(PolicyError::Shape(format!("step `{name}` must be a mapping"))),
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(PolicyError::Shape("steps must be a list or mapping".into())),
    };
    if steps.is_empty() || steps.len() > MAX_STEPS {
        return Err(PolicyError::Shape(format!("between 1 and {MAX_STEPS} steps")));
    }
    let steps = steps.into_iter().map(normalise_step).collect::<Result<Vec<_>, _>>()?;
    out.insert("steps".into(), Value::Array(steps));

    Ok(Value::Object(out))
}

fn normalise_step(step: Value) -> Result<Value, PolicyError> {
    let Value::Object(mut step) = step else {
        return Err(PolicyError::Shape("each step must be a mapping".into()));
    };
    only_keys(&step, STEP_KEYS, "step")?;
    let name = match step.remove("name") {
        Some(Value::String(name)) if !name.is_empty() => name,
        _ => return Err(PolicyError::Shape("every step needs a name".into())),
    };

    match step.remove("image") {
        Some(Value::String(image)) if image == STEP_SHELL => {}
        _ => return Err(PolicyError::Image(name)),
    }

    let commands = match step.remove("commands") {
        Some(Value::String(c)) => vec![Value::String(c)],
        Some(Value::Array(c)) if c.iter().all(Value::is_string) => c,
        _ => return Err(PolicyError::Shape(format!("step `{name}`: commands must be text or a list of text"))),
    };
    if commands.is_empty() || commands.len() > MAX_COMMANDS {
        return Err(PolicyError::Shape(format!("step `{name}`: between 1 and {MAX_COMMANDS} commands")));
    }

    let mut out = Map::new();
    out.insert("name".into(), escape(Value::String(name.clone())));
    out.insert("image".into(), Value::from(STEP_SHELL));
    out.insert("commands".into(), escape(Value::Array(commands)));

    if let Some(env) = step.remove("environment") {
        out.insert("environment".into(), check_environment(&name, env)?);
    }
    if let Some(when) = step.remove("when") {
        out.insert("when".into(), check_when(when)?);
    }
    if let Some(deps) = step.remove("depends_on") {
        out.insert("depends_on".into(), escape(string_list(deps, "depends_on")?));
    }
    match step.remove("failure") {
        None => {}
        Some(Value::String(f)) if f == "ignore" || f == "fail" => {
            out.insert("failure".into(), Value::String(f));
        }
        Some(_) => return Err(PolicyError::Shape(format!("step `{name}`: failure is `ignore` or `fail`"))),
    }

    check_lengths(&Value::Object(out.clone()))?;
    Ok(Value::Object(out))
}

fn check_environment(step: &str, env: Value) -> Result<Value, PolicyError> {
    let Value::Object(env) = env else {
        return Err(PolicyError::Shape(format!("step `{step}`: environment must be a mapping")));
    };
    let mut out = Map::new();
    for (key, value) in env {
        let valid = key.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let upper = key.to_ascii_uppercase();
        let denied = DENIED_ENV.contains(&upper.as_str())
            || DENIED_ENV_PREFIXES.iter().any(|p| upper.starts_with(p))
            || upper.ends_with("_PROXY");
        if !valid || denied {
            return Err(PolicyError::Environment(key));
        }
        let value = match value {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            // `from_secret` and friends: no secrets in the VM.
            _ => return Err(PolicyError::Environment(key)),
        };
        out.insert(key, escape(Value::String(value)));
    }
    Ok(Value::Object(out))
}

/// `when:` is a condition mapping or a list of them. Strings may substitute
/// only the repo-level variables in [`SUBSTITUTABLE`]; any other `$` is
/// refused rather than escaped, so conditions mean what they say.
fn check_when(when: Value) -> Result<Value, PolicyError> {
    let conditions = match when {
        Value::Array(list) => list,
        single @ Value::Object(_) => vec![single],
        _ => return Err(PolicyError::Shape("when must be a mapping or a list of mappings".into())),
    };
    for condition in &conditions {
        let Value::Object(map) = condition else {
            return Err(PolicyError::Shape("each when condition must be a mapping".into()));
        };
        only_keys(map, WHEN_KEYS, "when")?;
        check_substitutions(condition)?;
    }
    check_lengths(&Value::Array(conditions.clone()))?;
    Ok(Value::Array(conditions))
}

fn check_substitutions(value: &Value) -> Result<(), PolicyError> {
    match value {
        Value::String(s) => {
            let mut rest = s.as_str();
            while let Some(i) = rest.find('$') {
                let after = &rest[i + 1..];
                let Some(name) = after.strip_prefix('{').and_then(|a| a.split_once('}')).map(|(n, _)| n) else {
                    return Err(PolicyError::Substitution(s.clone()));
                };
                if !SUBSTITUTABLE.contains(&name) {
                    return Err(PolicyError::Substitution(s.clone()));
                }
                rest = &after[name.len() + 2..];
            }
            Ok(())
        }
        Value::Array(items) => items.iter().try_for_each(check_substitutions),
        Value::Object(map) => map.values().try_for_each(check_substitutions),
        _ => Ok(()),
    }
}

/// Escape `$` so Woodpecker's substitution leaves every string as written.
fn escape(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(s.replace('$', "$$")),
        Value::Array(items) => Value::Array(items.into_iter().map(escape).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, escape(v))).collect()),
        other => other,
    }
}

fn string_list(value: Value, what: &str) -> Result<Value, PolicyError> {
    match value {
        Value::String(s) => Ok(Value::Array(vec![Value::String(s)])),
        Value::Array(items) if items.iter().all(Value::is_string) => Ok(Value::Array(items)),
        _ => Err(PolicyError::Shape(format!("{what} must be text or a list of text"))),
    }
}

fn only_keys(map: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), PolicyError> {
    match map.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(key) => Err(PolicyError::Key { what: what.into(), key: key.clone() }),
        None => Ok(()),
    }
}

fn check_lengths(value: &Value) -> Result<(), PolicyError> {
    match value {
        Value::String(s) if s.len() > MAX_STRING => Err(PolicyError::TooLarge),
        Value::Array(items) => items.iter().try_for_each(check_lengths),
        Value::Object(map) => map.values().try_for_each(check_lengths),
        _ => Ok(()),
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PolicyError {
    #[error("not valid YAML: {0}")]
    Yaml(String),

    #[error("YAML {0} are not allowed")]
    YamlFeature(&'static str),

    #[error("expected one YAML document, found {0}")]
    Documents(usize),

    #[error("`{key}` is not allowed in a {what}")]
    Key { what: String, key: String },

    #[error("step `{0}` must use `image: multimeter`")]
    Image(String),

    #[error("environment variable `{0}` is not allowed (reserved name, or not a plain value)")]
    Environment(String),

    #[error("`{0}`: only ${{CI_REPO}}, ${{CI_REPO_DEFAULT_BRANCH}}, ${{CI_REPO_NAME}}, ${{CI_REPO_OWNER}} may be substituted in `when`")]
    Substitution(String),

    #[error("`$` in a key: {0:?}")]
    DollarKey(String),

    #[error("{0}")]
    Shape(String),

    #[error("file or value too large")]
    TooLarge,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const GOOD: &str = r#"
when:
  - event: push
    branch: ${CI_REPO_DEFAULT_BRANCH}
steps:
  - name: bench
    image: multimeter
    environment:
      TIER: fast
    commands:
      - echo "$HOME ${TIER}"
      - cargo run -p benchmark-battery -- run --tier "$TIER"
"#;

    #[test]
    fn map_form_steps_keep_their_order() {
        let yaml = "steps:\n  setup: {image: multimeter, commands: [a]}\n  bench: {image: multimeter, commands: [b]}\n";
        let out = normalise(yaml).expect("allowed");
        let names: Vec<_> = out["steps"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(names, ["setup", "bench"]);
    }

    #[test]
    fn dollar_in_any_key_is_refused() {
        for yaml in [
            "when: {branch: {\"${CI_COMMIT_MESSAGE}\": x}}\nsteps: [{name: a, image: multimeter, commands: [true]}]",
            "steps: [{name: a, image: multimeter, environment: {\"${CI_COMMIT_MESSAGE}\": x}, commands: [true]}]",
        ] {
            assert!(matches!(normalise(yaml), Err(PolicyError::DollarKey(_))), "{yaml}");
        }
    }

    #[test]
    fn good_pipeline_is_normalised() {
        let out = normalise(GOOD).expect("allowed");
        assert_eq!(out["labels"], json!({ "lane": "bench" }));
        assert_eq!(out["when"][0]["branch"], json!("${CI_REPO_DEFAULT_BRANCH}"));
        assert_eq!(out["steps"][0]["image"], json!("multimeter"));
        assert_eq!(out["steps"][0]["commands"][0], json!("echo \"$$HOME $${TIER}\""));
        assert_eq!(out["steps"][0]["environment"]["TIER"], json!("fast"));
    }

    #[test]
    fn output_is_a_fixed_point() {
        let once = normalise(GOOD).expect("allowed");
        // Undo the escaping Woodpecker would undo, then normalise again.
        let text = serde_json::to_string(&once).expect("json").replace("$$", "$");
        assert_eq!(normalise(&text).expect("still allowed"), once);
    }

    #[test]
    fn map_form_steps_become_a_list() {
        let out = normalise("steps:\n  one:\n    image: multimeter\n    commands: [true]\n")
            .unwrap_err();
        // `true` is a boolean, not text.
        assert!(matches!(out, PolicyError::Shape(_)));
        let out = normalise("steps:\n  one:\n    image: multimeter\n    commands: ['true']\n").expect("allowed");
        assert_eq!(out["steps"][0]["name"], json!("one"));
    }

    fn refused(yaml: &str) -> PolicyError {
        normalise(yaml).expect_err("should be refused")
    }

    const STEP: &str = "steps:\n  - name: s\n    image: multimeter\n    commands: [x]\n";

    #[test]
    fn other_shells_and_plugins_are_refused() {
        assert_eq!(refused("steps:\n  - name: s\n    image: bash\n    commands: [x]\n"), PolicyError::Image("s".into()));
        assert_eq!(refused("steps:\n  - name: s\n    image: Multimeter\n    commands: [x]\n"), PolicyError::Image("s".into()));
        assert_eq!(refused("steps:\n  - name: s\n    image: ${SHELL}\n    commands: [x]\n"), PolicyError::Image("s".into()));
        assert!(matches!(refused("steps:\n  - name: s\n    image: plugin-git\n    settings: {a: b}\n"), PolicyError::Key { .. }));
    }

    #[test]
    fn dangerous_keys_are_refused() {
        for extra in ["services: {}\n", "clone: {}\n", "variables: {}\n", "matrix: {}\n", "workspace: {}\n"] {
            assert!(matches!(refused(&format!("{extra}{STEP}")), PolicyError::Key { .. }), "{extra}");
        }
        for key in ["privileged: true", "volumes: [/:/host]", "entrypoint: [sh]", "secrets: [a]", "detach: true", "backend_options: {}"] {
            let yaml = format!("steps:\n  - name: s\n    image: multimeter\n    commands: [x]\n    {key}\n");
            assert!(matches!(refused(&yaml), PolicyError::Key { .. }), "{key}");
        }
    }

    #[test]
    fn labels_must_be_the_bench_lane() {
        assert!(normalise(&format!("labels: {{lane: bench}}\n{STEP}")).is_ok());
        assert!(matches!(refused(&format!("labels: {{lane: other}}\n{STEP}")), PolicyError::Shape(_)));
        assert!(matches!(refused(&format!("labels: {{lane: bench, platform: x}}\n{STEP}")), PolicyError::Shape(_)));
    }

    #[test]
    fn reserved_environment_is_refused() {
        for key in ["CI_PIPELINE_EVENT", "ci_commit_branch", "HTTPS_PROXY", "no_proxy", "PATH", "LD_PRELOAD", "WOODPECKER_X", "BASH_ENV", "GIT_SSH_COMMAND", "1BAD"] {
            let yaml = format!("steps:\n  - name: s\n    image: multimeter\n    commands: [x]\n    environment: {{{key}: v}}\n");
            assert_eq!(refused(&yaml), PolicyError::Environment(key.into()), "{key}");
        }
        let secret = "steps:\n  - name: s\n    image: multimeter\n    commands: [x]\n    environment: {TOKEN: {from_secret: t}}\n";
        assert_eq!(refused(secret), PolicyError::Environment("TOKEN".into()));
    }

    #[test]
    fn yaml_tricks_are_refused() {
        assert_eq!(refused(&format!("a: &x 1\n{STEP}")), PolicyError::YamlFeature("anchors"));
        assert_eq!(refused("steps: &s\n  - name: s\n    image: multimeter\n    commands: [x]\nalso: *s\n"), PolicyError::YamlFeature("anchors"));
        assert_eq!(refused(&format!("{STEP}x: !!binary aGk=\n")), PolicyError::YamlFeature("tags"));
        assert_eq!(refused(&format!("{STEP}---\n{STEP}")), PolicyError::Documents(2));
        assert!(matches!(refused(&format!("<<: {{a: 1}}\n{STEP}")), PolicyError::Key { .. }));
    }

    #[test]
    fn when_substitution_is_limited() {
        assert!(normalise(&format!("when:\n  branch: ${{CI_REPO_DEFAULT_BRANCH}}\n{STEP}")).is_ok());
        assert!(normalise(&format!("when: {{branch: '${{CI_REPO_OWNER}}-${{CI_REPO_NAME}}'}}\n{STEP}")).is_ok());
        for bad in ["${CI_COMMIT_MESSAGE}", "$CI_COMMIT_BRANCH", "${CI_REPO_DEFAULT_BRANCH", "a$b"] {
            let yaml = format!("when: {{branch: '{bad}'}}\n{STEP}");
            assert!(matches!(refused(&yaml), PolicyError::Substitution(_)), "{bad}");
        }
    }

    #[test]
    fn caps_apply() {
        let many: String = (0..=MAX_STEPS).map(|i| format!("  - name: s{i}\n    image: multimeter\n    commands: [x]\n")).collect();
        assert!(matches!(refused(&format!("steps:\n{many}")), PolicyError::Shape(_)));
        assert!(matches!(refused("steps: []\n"), PolicyError::Shape(_)));
        let long = "x".repeat(MAX_STRING + 1);
        assert_eq!(refused(&format!("steps:\n  - name: s\n    image: multimeter\n    commands: ['{long}']\n")), PolicyError::TooLarge);
    }
}
