//! Who sent a request: the program (harness), its session, and the subagent in it.
//!
//! Most programs say so in the headers. For the others the conversation itself tells: a request
//! goes on with an earlier one, and a subagent begins with the words of the call that made it.

use crate::pics::MARK;
use crate::tap::{End, Kind, Talk};
use serde_json::Value;
use std::hash::{Hash, Hasher};

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Who {
    /// the server, see `Info::place`
    pub place: String,
    pub harness: String,
    /// the session, or the subagent if it is one
    pub id: String,
    /// whose subagent it is
    pub parent: Option<String>,
}

/// headers that are looked at; all others are dropped
const OWN: [&str; 9] = [
    "x-claude-code-agent-id",
    "x-claude-code-session-id",
    "thread-id",
    "x-opencode-session-id",
    "x-session-id",
    "session-id",
    "session_id",
    "conversation_id",
    "x-session-affinity",
];
const PARENT: [&str; 4] = ["x-claude-code-parent-agent-id", "x-codex-parent-thread-id", "x-opencode-parent-session-id", "x-parent-session-id"];
const TITLE: &str = "x-title";

pub fn is_header(k: &str) -> bool {
    OWN.contains(&k) || PARENT.contains(&k) || k == TITLE
}

/// start of the User-Agent in small letters, and the name of the program
const NAMES: [(&str, &str); 21] = [
    ("claude-cli", "Claude Code"),
    ("claude-code", "Claude Code"),
    ("codex", "Codex"),
    ("opencode", "OpenCode"),
    ("kilo", "Kilo"),
    ("omp", "oh-my-pi"),
    ("oh-my-pi", "oh-my-pi"),
    ("pi", "Pi"),
    ("hermes", "Hermes"),
    ("qwen", "Qwen Code"),
    ("gemini", "Gemini CLI"),
    ("geminicli", "Gemini CLI"),
    ("cline", "Cline"),
    ("roo", "Roo Code"),
    ("zed", "Zed"),
    ("crush", "Crush"),
    ("charm", "Crush"),
    ("goose", "Goose"),
    ("aider", "Aider"),
    ("copilot", "Copilot"),
    ("mozilla", "Browser"),
];
/// libraries, which many programs use
const LIBRARIES: [&str; 9] = ["openai", "anthropic", "asyncopenai", "node", "bun", "python", "axios", "undici", "ai"];

/// The name of the program. `system` is what it tells the model first.
pub fn harness(agent: &str, title: Option<&str>, system: &str) -> String {
    let product: String = agent.trim().split(['/', ' ', '(']).next().unwrap_or("").chars().take(24).collect();
    let small = product.to_lowercase();
    let word = small.split(['-', '_']).next().unwrap_or("");
    if let Some(n) = NAMES.iter().find(|n| small == n.0 || small.starts_with(&format!("{}-", n.0)) || word == n.0 || n.0.len() > 5 && small.starts_with(n.0)) {
        return n.1.into();
    }
    if product.is_empty() || LIBRARIES.contains(&word) {
        let start: String = system.chars().take(600).collect();
        if start.contains("Hermes Agent") {
            return "Hermes".into();
        }
        if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
            return t.trim().chars().take(24).collect();
        }
    }
    if product.is_empty() { "unknown program".into() } else { product }
}

/// What the request itself says: its session or subagent, and the parent.
pub fn named(headers: &[(String, String)], body: &Value) -> (Option<String>, Option<String>) {
    let get = |k: &str| headers.iter().find(|h| h.0 == k).map(|h| tidy(&h.1)).filter(|v| !v.is_empty());
    let own = OWN.iter().find_map(|k| get(k)).or_else(|| {
        let user = body["metadata"]["user_id"].as_str().unwrap_or("");
        let inner: Value = serde_json::from_str(user).unwrap_or(Value::Null);
        let old = user.split_once("_session_").map(|s| s.1);
        let v = inner["session_id"].as_str().or(old).or(body["prompt_cache_key"].as_str()).or(body["metadata"]["session_id"].as_str());
        v.or(body["session_id"].as_str()).map(tidy).filter(|v| !v.is_empty())
    });
    let session = get("x-claude-code-session-id").filter(|_| get("x-claude-code-agent-id").is_some());
    // a thread in the session of another one
    let thread = get("session-id").or(get("session_id")).filter(|_| get("thread-id").is_some());
    let parent = PARENT.iter().find_map(|k| get(k)).or(session).or(thread).filter(|p| Some(p) != own.as_ref());
    (own, parent)
}

fn tidy(s: &str) -> String {
    let s: String = crate::logs::sanitize(s).chars().take(80).collect();
    // Kilo asks for the title of a session under a name of its own
    s.trim().trim_start_matches("title-").to_string()
}

/// A name for the conversation of a request without one: that of the request it goes on with.
pub fn guess<'a>(harness: &str, keys: &[u64], talks: impl Iterator<Item = &'a Talk>, now: f64) -> String {
    let common = |t: &Talk| t.keys().iter().zip(keys).take_while(|(a, b)| a == b).count();
    let first = |t: &Talk| t.all.iter().position(|m| m.0 == "user" || m.0 == "prompt").unwrap_or(usize::MAX - 1) + 1;
    let goes_on = |t: &&Talk| {
        let n = t.keys().len();
        // the first words of the user are the same, and it is longer, or sent again
        t.who.harness == harness && t.who.id.starts_with('~') && common(t) >= first(t) && (keys.len() > n || t.keys() == keys || t.state != End::Done)
    };
    talks.filter(goes_on).max_by_key(|t| (common(t), t.id)).map_or_else(
        || {
            let mut h = std::hash::DefaultHasher::new();
            (harness, keys, now.to_bits()).hash(&mut h);
            format!("~{:016x}", h.finish())
        },
        |t| t.who.id.clone(),
    )
}

/// tools that start a subagent
const SPAWN: [&str; 12] = [
    "task",
    "agent",
    "subagent",
    "spawn_agent",
    "spawn_subagent",
    "delegate_task",
    "delegate",
    "dispatch_agent",
    "new_task",
    "create_agent",
    "run_agent",
    "followup_task",
];

/// The call that made a subagent whose prompt is `text`: the session it was in, and a title.
pub fn spawner<'a>(harness: &str, id: &str, text: &str, talks: impl DoubleEndedIterator<Item = &'a Talk>) -> Option<(String, String)> {
    talks.rev().filter(|t| t.who.harness == harness && t.who.id != id).find_map(|t| {
        let calls = t.out.iter().filter(|o| o.0 == Kind::Tool).flat_map(|o| calls(&o.1));
        let best = calls.filter_map(|v| within(&v, text)).max_by_key(|m| m.0)?;
        Some((t.who.id.clone(), best.1))
    })
}

/// The arguments of the calls that start subagents.
fn calls(s: &str) -> Vec<Value> {
    calls_to(s, |n| SPAWN.contains(&n))
}

/// The arguments of the calls to some tools. One part can have several calls.
pub fn calls_to(s: &str, is: impl Fn(&str) -> bool) -> Vec<Value> {
    let mut at = 0;
    let mut v = vec![];
    for l in s.split_inclusive('\n') {
        let start = at;
        at += l.len();
        let name = l.split([' ', '{']).next().unwrap_or("").trim().to_lowercase();
        // some put the name of a server or group before it
        let last = name.rsplit(['.', ':']).next().unwrap_or("");
        if is(last) {
            let rest = s[start..].trim_start_matches(|c| c != '{' && c != '\n');
            v.extend(serde_json::Deserializer::from_str(rest).into_iter::<Value>().next().and_then(Result::ok));
        }
    }
    v
}

/// The longest text of a call that the prompt has too: its length, and a title.
fn within(v: &Value, prompt: &str) -> Option<(usize, String)> {
    match v {
        Value::Array(a) => a.iter().filter_map(|x| within(x, prompt)).max_by_key(|m| m.0),
        Value::Object(o) => {
            let has = |s: &&str| s.len() >= 8 && prompt.contains(crate::tap::clean(s).trim());
            let own = o.values().filter_map(Value::as_str).filter(has).max_by_key(|s| s.len()).map(|s| {
                let label = ["description", "title", "task_name", "name", "label"].iter().find_map(|k| o.get(*k)?.as_str());
                (s.len(), title(label.filter(|l| !l.trim().is_empty()).unwrap_or(s)))
            });
            own.into_iter().chain(o.values().filter(|x| x.is_object() || x.is_array()).filter_map(|x| within(x, prompt))).max_by_key(|m| m.0)
        }
        _ => None,
    }
}

/// The first line of a message that a person may have written. Empty if there is none.
pub fn title(s: &str) -> String {
    let mut rest = s.trim_start();
    let mut hidden = "";
    // what programs put before it, in marks
    while let Some(t) = rest.strip_prefix('<') {
        let name = t.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').next().unwrap_or("");
        let end = format!("</{name}>");
        let Some(i) = rest.find(&end).filter(|_| !name.is_empty()) else { break };
        if !["system-reminder", "environment_context", "user_instructions"].contains(&name) && hidden.is_empty() {
            hidden = &rest[..i];
        }
        rest = rest[i + end.len()..].trim_start();
    }
    // a note of the program on a line of its own
    if let Some((_, t)) = rest.split_once('\n').filter(|(l, t)| l.starts_with('[') && l.trim_end().ends_with(']') && !t.trim().is_empty()) {
        rest = t.trim_start();
    }
    if rest.starts_with("# AGENTS.md") {
        return String::new();
    }
    let line = |s: &str| {
        let l = s.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('<') && !l.starts_with(MARK));
        crate::logs::sanitize(l.unwrap_or("")).chars().take(200).collect::<String>()
    };
    let t = line(rest);
    let t = if t.is_empty() { line(hidden) } else { t };
    // Kilo puts quotes around what comes from the command line
    t.strip_prefix('"').and_then(|x| x.strip_suffix('"')).filter(|x| !x.contains('"')).map(String::from).unwrap_or(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn h(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|x| (x.0.to_string(), x.1.to_string())).collect()
    }

    /// As the programs sent them on 2026-12-30.
    #[test]
    fn headers_tell_session_and_parent() {
        let s = |x: &str| Some(x.to_string());
        let none = Value::Null;
        let n = |v: &[(&str, &str)]| named(&h(v), &none);
        assert_eq!(n(&[("x-claude-code-session-id", "S")]), (s("S"), None));
        assert_eq!(n(&[("x-claude-code-session-id", "S"), ("x-claude-code-agent-id", "a")]), (s("a"), s("S")));
        assert_eq!(n(&[("x-claude-code-session-id", "S"), ("x-claude-code-agent-id", "b"), ("x-claude-code-parent-agent-id", "a")]), (s("b"), s("a")));
        assert_eq!(n(&[("session-id", "S"), ("thread-id", "S")]), (s("S"), None));
        assert_eq!(n(&[("session-id", "S"), ("thread-id", "T"), ("x-codex-parent-thread-id", "U")]), (s("T"), s("U")));
        assert_eq!(n(&[("session-id", "S"), ("thread-id", "T")]), (s("T"), s("S")));
        // OpenCode keeps the other names on the parent, for the cache
        let o = [("x-session-id", "S"), ("x-session-affinity", "S"), ("x-opencode-session-id", "c"), ("x-parent-session-id", "S")];
        assert_eq!(n(&o), (s("c"), s("S")));
        assert_eq!(n(&[("x-session-id", "title-ses_1")]), (s("ses_1"), None));
        assert_eq!(n(&[]), (None, None));
        let old = json!({"metadata": {"user_id": "user_1_account__session_abc"}});
        let new = json!({"metadata": {"user_id": "{\"session_id\":\"abc\"}"}});
        assert_eq!((named(&[], &old).0, named(&[], &new).0), (s("abc"), s("abc")));
        assert_eq!(named(&[], &json!({"prompt_cache_key": "k"})).0, s("k"));
    }

    #[test]
    fn names_of_programs() {
        let n = |a: &str| harness(a, None, "");
        let got = [
            "claude-cli/2.1.351 (external, sdk-cli)",
            "codex_exec/0.180.0 (Arch Linux)",
            "opencode/latest/2.6.7/cli",
            "Kilo-Code/7.10.0 ai-sdk",
            "omp/19.9.0",
            "pi (linux 7.4.0; x64)",
            "HermesAgent/1",
            "Hermes-Agent/1",
            "curl/8.1",
            "",
        ]
        .map(n);
        assert_eq!(got, ["Claude Code", "Codex", "OpenCode", "Kilo", "oh-my-pi", "Pi", "Hermes", "Hermes", "curl", "unknown program"]);
        assert_eq!(harness("OpenAI/Python 2.1", None, "You are Hermes Agent, made by"), "Hermes");
        assert_eq!((harness("OpenAI/JS 5", Some("My App"), ""), harness("OpenAI/JS 5", None, "")), ("My App".into(), "OpenAI".into()));
    }

    #[test]
    fn titles_are_what_a_person_wrote() {
        assert_eq!(title("<system-reminder>\nToday: x\n</system-reminder>\n\n fix it\nplease"), "fix it");
        assert_eq!(title("<environment_context>\n  <cwd>/x</cwd>\n shell\n</environment_context>"), "");
        assert_eq!(title("# AGENTS.md instructions for /x\n\nbe nice"), "");
        assert_eq!((title("[App: sent by \"x\", not the user.]\n\nRead it"), title("[a]")), ("Read it".into(), "[a]".into()));
        assert_eq!((title("\"do it\""), title("\"a\" or \"b\"")), ("do it".into(), "\"a\" or \"b\"".into()));
        assert_eq!((title("<task>\nfind it\n</task>"), title("<x>\nfix it"), title("a < b")), ("find it".into(), "fix it".into(), "a < b".into()));
    }

    #[test]
    fn calls_that_start_subagents() {
        let v = calls("\nbash {\"command\": \"task {}\"}\nmulti.spawn_agent {\"message\": \"look around\"}\nTask {\"a\": {\n\"b\": 1}}\ntask {\"cut");
        assert_eq!(v, [json!({"message": "look around"}), json!({"a": {"b": 1}})]);
        let c = json!({"context": "all of it", "tasks": [{"task": "count the files", "name": "Counter"}, {"task": "read the readme file"}]});
        assert_eq!(within(&c, "# Task\ncount the files\n"), Some((15, "Counter".into())));
        assert_eq!(within(&c, "all of it: read the readme file"), Some((20, "read the readme file".into())));
        assert_eq!(within(&c, "something else"), None);
    }
}
