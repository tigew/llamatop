//! Finds code by how it looks. Snippets come without ``` marks, without a language, or cut
//! somewhere in the middle, so the marks alone say little.

use crate::code::{self, Lang, Named};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Looks {
    Empty,
    Prose,
    /// could be either
    Unclear,
    Code,
    /// nobody writes this in a text
    SureCode,
}
use Looks::*;

/// Words that begin a line of code when the rest of the line fits.
#[rustfmt::skip]
const STARTS: &[&str] = &[
    "fn", "pub", "impl", "let", "const", "static", "struct", "enum", "trait", "mod", "use", "unsafe", "async", "await", "def", "class", "return", "import",
    "from", "func", "function", "var", "type", "typedef", "void", "int", "char", "bool", "float", "double", "long", "unsigned", "size_t", "auto", "template",
    "namespace", "using", "public", "private", "protected", "export", "extern", "inline", "package", "interface", "union", "switch", "case", "break",
    "continue", "elif", "else", "endif", "try", "catch", "except", "finally", "throw", "raise", "yield", "local", "theorem", "lemma", "SELECT", "INSERT",
    "UPDATE", "CREATE", "FROM", "RUN", "COPY", "if", "for", "while", "with", "match", "print", "assert", "del", "pass", "virtual", "override",
];
#[rustfmt::skip]
const COMMANDS: &[&str] = &[
    "sudo", "apt", "apt-get", "pip", "pip3", "npm", "npx", "yarn", "pnpm", "cargo", "git", "cd", "ls", "cat", "echo", "mkdir", "rm", "cp", "mv", "curl", "wget",
    "docker", "cmake", "make", "python", "python3", "bash", "sh", "source", "chmod", "tar", "unzip", "grep", "sed", "awk", "find", "ssh", "scp", "brew", "pacman",
    "dnf", "adb", "gradle", "systemctl", "kubectl", "node", "go", "rustup", "uv", "conda", "export", "set", "nix", "ninja", "gcc", "clang", "llama-server", "llama-cli",
];

/// The number before a line of a file: bytes up to the digits and behind all of it, and the number.
/// Agents write `12:`, `12|`, ` *12:` for a hit, `+12ab|` and `-12--|` in a change.
fn numbering(s: &str) -> Option<(usize, usize, usize)> {
    let lead = s.len() - s.trim_start().len();
    let sign = s[lead..].starts_with(['*', '>', '+', '-']) as usize;
    let from = lead + sign;
    let digits = |r: &str| r.bytes().take_while(u8::is_ascii_digit).count();
    let n = digits(&s[from..]);
    if !(1..=7).contains(&n) {
        return None;
    }
    let value = s[from..from + n].parse().ok()?;
    let r = &s[from + n..];
    // two letters that stand for what is in the line
    let anchor = |r: &str| r.len() > 1 && (r.as_bytes()[..2].iter().all(u8::is_ascii_lowercase) || r.starts_with("--"));
    if anchor(r) {
        let mut end = 2;
        // `35ab-44cd|`: lines that were folded
        if let Some(t) = r[2..].strip_prefix('-')
            && digits(t) > 0
            && anchor(&t[digits(t)..])
        {
            end += 1 + digits(t) + 2;
        }
        return r[end..].starts_with('|').then_some((from, from + n + end + 1, value));
    }
    // an older form: `12#VK:`
    if let Some(t) = r.strip_prefix('#')
        && t.len() > 2
        && t.as_bytes()[..2].iter().all(u8::is_ascii_uppercase)
        && t[2..].starts_with(['|', ':'])
    {
        return Some((from, from + n + 4, value));
    }
    let seps: &[&str] = if sign > 0 { &[":", "|"] } else { &[":", "|", "→", "\t", " |", " │", "│"] };
    let sep = seps.iter().find(|x| r.starts_with(**x))?;
    // a time of day
    let b = r.as_bytes();
    if n < 3
        && b.len() > 3
        && b[0] == b':'
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && (b[3] == b':' || b[3] == b' ' && sign == 0 && n == 2 && value < 24)
    {
        return None;
    }
    Some((from, from + n + sep.len(), value))
}

/// What stands before the code in listings: `12:`, `12|`, `src/a.rs:12:`. With the language that
/// the path tells.
pub fn number(s: &str) -> (usize, Option<&'static Lang>) {
    if let Some(n) = numbering(s) {
        return (n.1, None);
    }
    let lead = s.len() - s.trim_start().len();
    let r = &s[lead..];
    let digits = |r: &str| r.bytes().take_while(u8::is_ascii_digit).count();
    let path = r.split(':').next().unwrap_or("");
    if path.len() < r.len() && path.contains('.') && !path.contains(' ') && !path.contains("//") {
        let n = digits(&r[path.len() + 1..]);
        let end = path.len() + 1 + n;
        if n > 0 && r[end..].starts_with([':', ' ', '-']) {
            return (lead + end + 1, code::find_path(path));
        }
    }
    (0, None)
}

/// The number before a line of a file, as in `12: text`.
pub fn count(s: &str) -> Option<usize> {
    numbering(s).map(|n| n.2)
}

/// '+' or '-' before the number: the line came or went.
pub fn sign(s: &str) -> Option<char> {
    numbering(s).and_then(|n| s[..n.0].chars().next_back()).filter(|c| ['+', '-'].contains(c))
}

/// What `git diff --stat` prints: ` src/a.rs | 12 ++--`, `2 files changed, 3 insertions(+)`.
fn is_change_count(t: &str) -> bool {
    let bar = t.rsplit_once(" | ").is_some_and(|(_, r)| {
        let r = r.trim_start();
        let rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
        rest.len() < r.len() && rest.trim().bytes().all(|c| b"+-".contains(&c)) || r.starts_with("Bin ")
    });
    bar || t.contains(" changed, ") && t.ends_with("(+)") | t.ends_with("(-)")
}

fn first_word(t: &str) -> &str {
    t.split(' ').next().unwrap_or("")
}

pub fn line(s: &str) -> Looks {
    let t = s.trim();
    if t.is_empty() {
        return Empty;
    }
    if t.len() > 2000 {
        return Unclear;
    }
    let b = t.as_bytes();
    let indent = s.len() - s.trim_start().len();
    if is_asm(t) {
        return SureCode;
    }
    // what programs write before a line of a log or of a list of files, a link, a place in a program
    let time = b.len() > 9 && (b[4] == b'-' && b[7] == b'-' && b[..4].iter().all(u8::is_ascii_digit) || b[0] == b'[' && b[3] == b':' && b[6] == b':');
    if time
        || b.len() > 10 && b"-dlcbps".contains(&b[0]) && b[1..10].iter().all(|c| b"rwxsStT-".contains(c)) && b[1..10].contains(&b'r')
        || t.starts_with("==") && t.ends_with("==")
        || t.starts_with("--> ")
        || is_change_count(t)
        || ["B)", "lines)", "bytes)", "%)"]
            .iter()
            .any(|e| t.strip_suffix(e).is_some_and(|t| t.trim_end().ends_with(|c: char| c.is_ascii_digit() || "KMG ".contains(c))))
        || t.starts_with("at ") && t.ends_with(')') && t.contains(" (")
    {
        return Unclear;
    }
    // `[src/a.rs#A1B2]`: the head of a file
    if t.starts_with('[') && t.ends_with(']') && t.contains('#') && !t.contains([' ', '"', '(']) && t.len() > 3 && t.as_bytes()[1] != b'#' {
        return Prose;
    }
    // `public final class Name`, with its { on the next line
    let words_of = t.split_whitespace().take(5).collect::<Vec<_>>();
    if ["public", "private", "protected", "abstract", "final", "static", "sealed", "open", "data"].contains(&words_of[0])
        && words_of.iter().any(|w| ["class", "interface", "enum", "record", "@interface"].contains(w))
        && !t.ends_with(['.', ':', '?'])
    {
        return SureCode;
    }
    if t.starts_with("|| ") || t.starts_with("&& ") || t.starts_with("Self {") || t == "default:" {
        return Code;
    }
    if t.starts_with('[') && t.contains("](") && !t.ends_with([';', '{']) || t.starts_with(['•', '●', '◦', '▸', '▪', '☑', '☐', '✓', '✅', '❌'])
    {
        return Prose;
    }
    if ["\"\"\"", "'''"].iter().any(|q| t.starts_with(q)) {
        return Code;
    }
    // marks of Markdown
    if ["- ", "* ", "+ ", "> ", "|", "![", "[!", "**"].iter().any(|m| t.starts_with(m)) {
        return if t.ends_with([';', '{']) && !t.contains("**") { Code } else { Prose };
    }
    let hashes = b.iter().take_while(|c| **c == b'#').count();
    if hashes > 0 {
        let word = t[hashes..].trim_start().split([' ', '(', '<', '"']).next().unwrap_or("");
        let c = ["include", "define", "if", "ifdef", "ifndef", "endif", "else", "elif", "undef", "pragma", "error"];
        if hashes == 1 && c.contains(&word) && (b.get(1) != Some(&b' ') || ["include", "define", "pragma"].contains(&word)) {
            return SureCode;
        }
        return if t.starts_with("#!/") || t.starts_with("#[") || t.starts_with("#![") { SureCode } else { Unclear };
    }
    // HTML that is usual in Markdown
    if ["<!--", "<details", "</details", "<summary", "</summary", "<br", "<p", "</p", "<img", "<a ", "</a", "<div", "</div", "<h"]
        .iter()
        .any(|m| t.starts_with(m))
    {
        return Unclear;
    }
    if ["//", "/*", "*/", "@@ ", "$ ", ">>> ", "<?"].iter().any(|m| t.starts_with(m)) {
        return SureCode;
    }
    // the shell
    let block = ["if ", "elif ", "while ", "for ", "until "].iter().any(|k| t.starts_with(k));
    if block && (t.ends_with("; then") || t.ends_with("; do") || t.ends_with("; fi") || t.ends_with("; done") || t.contains("; then ") || t.contains("; do "))
        || t.ends_with(";;")
        || t.starts_with("trap ") && t.ends_with(" EXIT")
        || first_word(t).ends_with("()") && t.ends_with(['{', '}'])
    {
        return SureCode;
    }
    if ["fi", "done", "esac", "then", "do"].contains(&t) || (t.contains(" || ") || t.contains(" && ")) && !t.contains('`') && !t.ends_with(['.', ':', '?']) {
        return Code;
    }
    if ["}", "{", "};", ");", "})", "});", "},", "),", "]", "],", "[", "(", ")", "} else {", "end", "...", "else:", "try:"].contains(&t) {
        return Code;
    }
    // numbered lists
    let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") ")) {
        return Prose;
    }

    let words: Vec<&str> = t.split_whitespace().collect();
    let first = words[0];
    // a word of a text: letters, with a mark around it at most
    let plain = |w: &&str| {
        let w = w.trim_matches(['.', ',', ':', ';', '!', '?', '(', ')', '"', '\'', '`', '*', '’', '“', '”']);
        !w.is_empty()
            && w.chars().all(|c| c.is_alphabetic() || c == '\'' || c == '’' || c == '-')
            && !(w.chars().skip(1).any(char::is_uppercase) && w.chars().any(char::is_lowercase))
    };
    let share = words.iter().filter(|w| plain(w)).count() as f64 / words.len() as f64;
    let op = ["==", "!=", "&&", "||", "->", "=>", "::", "+=", "-=", ":=", "<<", ">>", "()", "[]", "();", "++", "</", "/>"];
    let ops = op.iter().filter(|o| t.contains(**o)).count();
    let brackets = t.bytes().filter(|c| b"(){}[]<>;=".contains(c)).count();
    let key = STARTS.contains(&first.trim_end_matches([':', '(', ';', '{']));

    // `name = value`, `name.field[1] = value`, `Type name = value`
    let left = t.split(" = ").next().unwrap_or("");
    let assigns = left.len() < t.len()
        && left.split_whitespace().count() <= 5
        && left.chars().all(|c| c.is_alphanumeric() || "_.[]*&:<>, $'()\"-".contains(c))
        && !left.contains('`');
    if assigns && (t.ends_with([';', ')', ']', '}', '{', '"', '\'', ',', '\\', '(', '[']) || words.len() <= 6) {
        return SureCode;
    }
    let entity =
        t.rsplit('&').next().is_some_and(|e| e.len() < t.len() && e.len() < 9 && e.trim_end_matches(';').chars().all(|c| c.is_alphanumeric() || c == '#'));
    if t.ends_with(';') && !entity && (brackets > 1 || ops > 0 || share < 0.6 || words.len() <= 4) && !t.contains('`') {
        return SureCode;
    }
    if t.ends_with('{') && (brackets > 1 || words.len() <= 6) {
        return SureCode;
    }
    // "key": value
    if b[0] == b'"' && t[1..].find('"').is_some_and(|n| t[n + 2..].trim_start().starts_with(':')) {
        return SureCode;
    }
    // a text in a list of arguments, and a call that goes on in the next line
    if b[0] == b'"' && (t.ends_with("\",") || t.ends_with("\\n\"")) || first.contains("(\"") && !first.starts_with('(') {
        return Code;
    }
    // <tag ...>
    if b[0] == b'<' && t.ends_with('>') && b.get(1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'/') {
        return Code;
    }
    if key {
        let ends = t.ends_with([':', '{', ';', '(', ',', ')']) || t.ends_with("->");
        let py = ["def ", "class ", "elif ", "if ", "for ", "while ", "with ", "except", "else:", "try:"].iter().any(|k| t.starts_with(k)) && t.ends_with(':');
        let sure = t.starts_with("def ") && t.contains('(')
            || t.starts_with("fn ")
            || t.starts_with("pub ")
            || t.starts_with("impl") && t.contains('{')
            || t.starts_with("import ") && words.len() <= 4
            || t.starts_with("from ") && t.contains(" import ")
            || t.starts_with("use ") && t.contains("::")
            || t.starts_with("func ") && t.contains('(')
            || t.starts_with("SELECT ") && t.contains(" FROM ");
        if sure || py && (brackets > 0 || t.contains(['_', '.']) || indent > 0) || first == "return" && (brackets > 0 || ops > 0 || indent > 0) {
            return SureCode;
        }
        if ops > 0 || brackets > 1 && share < 0.8 || ends && (brackets > 0 || share < 0.75) || indent > 1 && words.len() <= 4 {
            return Code;
        }
    }
    if COMMANDS.contains(&first) || first.starts_with("./") || first.starts_with("~/") {
        let flag = words.iter().any(|w| w.starts_with('-') && w.len() > 1 || w.contains('/') || w.contains('$') || *w == "&&" || *w == "|");
        if flag || ["git", "pip", "npm", "cargo", "apt", "sudo", "docker", "cd", "mkdir", "brew"].contains(&first) && words.len() <= 5 {
            return if flag { SureCode } else { Code };
        }
    }
    // a call on a line of its own, or a part of one
    let call = first.find('(').is_some_and(|n| n > 0 && first[..n].chars().all(|c| c.is_alphanumeric() || "_.:>-!<".contains(c)));
    if call && t.ends_with([')', ',', '(', '{', ';', '\\']) && !t.starts_with('(') {
        return Code;
    }
    if (words.len() >= 3 || t.ends_with(['.', ':', '?', '!'])) && share > 0.7 && ops < 2 {
        return Prose;
    }
    if t.contains('`') && words.len() > 2 {
        return Prose;
    }
    if ops > 0 && share < 0.6 || t.ends_with([',', '\\', '(', ')', ']', '|']) && share < 0.5 && (indent > 0 || brackets > 1) {
        return Code;
    }
    if words.len() >= 7 && share > 0.5 { Prose } else { Unclear }
}

/// The share of code in the first lines of a text that say something. None if none does.
pub fn share(text: &str) -> Option<f64> {
    let (mut code, mut all) = (0, 0);
    for l in text.lines().take(80) {
        match line(&l[number(l).0..]) {
            Code | SureCode => (code, all) = (code + 1, all + 1),
            Prose => all += 1,
            _ => {}
        }
    }
    (all > 0).then(|| code as f64 / all as f64)
}

/// Does unmarked code begin with the first line of `text`? None: what follows has to tell.
/// `growing`: half a line at the end says nothing yet.
pub fn begins(text: &str, growing: bool) -> Option<bool> {
    let text = if growing && !text.ends_with('\n') { &text[..text.rfind('\n')?] } else { text };
    let (mut code, mut sure) = (0, 0);
    let mut lines = text.split('\n');
    for (i, l) in lines.by_ref().take(12).enumerate() {
        match line(&l[number(l).0..]) {
            Code => code += 1,
            SureCode => (code, sure) = (code + 1, sure + 1),
            Prose => return Some(false),
            _ if i == 0 => return Some(false),
            Empty if sure > 0 => return Some(true),
            _ => {}
        }
        if code > 1 && sure > 0 {
            return Some(true);
        }
    }
    if lines.next().is_some() { Some(false) } else { None }
}

#[derive(Clone, Copy, PartialEq)]
enum At {
    Start,
    End,
    /// anywhere, each pattern once in a line
    In,
}

/// What speaks for a language in one line. A second table would not be more right, only longer:
/// `known_pieces` measures it.
#[rustfmt::skip]
const SIGNS: &[(&str, i32, At, &[&str])] = &[
    ("rust", 4, At::Start, &["fn ", "pub fn", "pub(crate)", "pub(super)", "pub async fn", "pub const ", "pub static ", "pub mod ", "pub use ", "pub type ", "pub trait ", "pub enum ",
        "pub struct", "impl ", "impl<", "let mut ", "#[", "#![", "use crate", "use std", "use super", "mod ", "unsafe ", "if let ", "while let ", "Some(", "Ok(", "Err(", "None =>", "_ =>"]),
    ("rust", 2, At::Start, &["match ", "use ", "///", "//!", "} else if let ", "pub ", "where", ".map(|", ".filter(|", "trait "]),
    ("rust", 2, At::In, &["&mut ", "&self", "println!(", "format!(", "vec![", "assert!(", "assert_eq!(", "panic!(", "matches!(", ".unwrap()", ".unwrap_or", ".expect(\"", ".clone()", ".iter()",
        ".into()", ".to_string()", ".as_ref()", ".as_str()", ".borrow", "Some(", "&str", "Vec<", "Option<", "Result<", "Box<", "Arc<", "Rc<", "&'", "|x|", "(|", "&dyn ", "dyn ", "..=", "Self::",
        "Self {", " as usize", " as u32", " as i32", " as u8", " as f32", " as f64", ": u8", ": u16", ": u32", ": u64", ": i32", ": i64", ": f32", ": f64", ": usize", ": bool,", ": String,", "String::from",
        "&& self.", "(self.", "::new(", "::default()", "if let ", " ref "]),
    ("python", 4, At::Start, &["def ", "elif ", "except ", "except:", "async def ", "#!/usr/bin/env python", "#!/usr/bin/python", "\"\"\"", "if __name__", "with open("]),
    ("python", 2, At::Start, &["print(", "@", "raise ", "assert ", "yield ", "lambda ", "pass", "from ", "for "]),
    ("python", 2, At::In, &["self.", " None", "=None", "True", "False", " not in ", " is not ", "__", "print(f", " in range(", " in enumerate(", "lambda ", "len(", "os.path", ".append(", ".join(", "f\"", "f'", "np.",
        " for x in", " if not ", "struct.unpack", ".items()", "isinstance(", "**", "r'", "b'"]),
    ("cpp", 4, At::Start, &["#include", "#define", "#ifdef", "#ifndef", "#if ", "#endif", "#pragma", "#undef", "#else", "typedef ", "template<", "template <", "namespace ", "LLAMA_API", "for (int ", "for (auto", "for (size_t",
        "struct ", "union ", "std::", "u32 ", "s32 ", "u16 ", "s16 ", "u8 ", "s8 ", "f32 "]),
    ("cpp", 2, At::Start, &["extern ", "static ", "int ", "void ", "char ", "float ", "double ", "unsigned ", "auto ", "size_t ", "uint", "inline ", "goto ", "const char", "for (uint", "for (const "]),
    ("cpp", 1, At::Start, &["for (", "if (", "else", "case ", "} else"]),
    ("cpp", 2, At::In, &["std::", "size_t", "int8_t", "int16_t", "int32_t", "int64_t", "uint", "nullptr", "NULL", "const char", "const auto", "(void)", "(u32)", "(s32)", "(int)", "(float)", "(char", "(u8", "(s16", "(s32 *", "sizeof(",
        "printf(", "u32 ", "s32 ", "u16 ", "s16 ", "f32 ", "void *", "char *", "int *", "unsigned ", "static_cast<", "&&"]),
    ("cpp", 1, At::In, &["->", "void ", "int ", "::", "bool ", "float "]),
    ("javascript", 3, At::Start, &["const ", "function ", "export ", "import {", "import * as", "async function", "await ", "describe(", "it(", "test(", "expect(", "module.exports", "} catch {", "} catch (e", "#!/usr/bin/env node", "//#region"]),
    ("javascript", 1, At::Start, &["let ", "var ", "return ", "if (", "} else ", "})", "},"]),
    ("javascript", 3, At::In, &["===", "!==", "console.", "await ", "require(", "undefined", "document.", "window.", "JSON.", ") => ", "() =>", "Object.", "typeof ", "process.", "Math.", " ?? ", "function(", "function ("]),
    ("javascript", 1, At::In, &["=> ", "?.", "null", "new ", "`", ".length", "async "]),
    ("typescript", 4, At::In, &["Promise<", "?: string", "?: number", "?: boolean", ": string,", ": string;", ": string |", ": string)", ": string =", ": number,", ": number;", ": number)", ": boolean;", ": boolean,", ": boolean)", "readonly ",
        " as const", ": unknown", "Record<string", ": any", "import type ", "export interface", "export type", "| null;", "| undefined"]),
    ("typescript", 2, At::Start, &["interface ", "type ", "export ", "readonly ", "| \"", "| '"]),
    ("go", 4, At::Start, &["func (", "defer ", "import (", "go func", "if err ", "if err :=", "return err", "t.Fatal", "t.Error", "t.Run("]),
    ("go", 2, At::Start, &["func ", "package ", "type ", "case "]),
    ("go", 4, At::In, &[" := ", "err != nil", "fmt.", "chan ", "[]byte", "[]string", "interface{}", "map[string]", " nil {", "%v", ") error"]),
    ("go", 1, At::In, &["nil", "func("]),
    ("bash", 1, At::In, &[" --", " && ", "$(", "${", " | ", "\"$", "2>", "$1"]),
    ("bash", 4, At::End, &["; then", "; do", "; fi", ";;", "; done"]),
    ("bash", 4, At::Start, &["#!/bin", "#!/usr/bin/env bash", "$ ", "set -e", "if [", "[[ ", "[ ", "elif ["]),
    ("java", 4, At::Start, &["public ", "private ", "protected ", "@Override", "@Inject", "@Nullable", "@Test", "@Getter", "@Slf4j", "import java", "import com.", "import net.", "import org.", "import static ", "final ", "static final"]),
    ("java", 2, At::Start, &["package ", "boolean ", "String ", "List<", "Map<", "Set<", "int ", "long ", "throw new ", "return new "]),
    ("java", 1, At::Start, &["for (", "if (", "else", "case "]),
    ("java", 3, At::In, &["System.out", "ArrayList<", "HashMap<", "Arrays.", "List.of(", "Collections.", ".equals(", ".stream()", ".builder()", ".build()", "ID.", "Integer.", "Optional<", " throws ", " instanceof ", " implements ", " extends ", "@Override", ".class", "log.debug(",
        "boolean ", "public "]),
    ("java", 1, At::In, &["new ", "String ", "null", ".get(", ".add(", "this."]),
    ("kotlin", 5, At::Start, &["fun ", "val ", "private fun", "private val", "private var", "override fun", "internal ", "data class", "companion object", "suspend ", "private const val", "const val", "sealed ", "lateinit ", "override val", "import android", "import kotlin", "when ("]),
    ("kotlin", 2, At::Start, &["var ", "object ", "enum class", "is ", "private ", "class "]),
    ("kotlin", 3, At::In, &["fun ", "val ", "?.", "?:", " it.", "{ it", "(it)", "listOf(", "mapOf(", "mutableListOf", "mutableMapOf", "emptyList", ": Int", ": String", ": Boolean", ": Long", ".let {", ".apply {", "!!", " by lazy", " until ", ".isEmpty()"]),
    ("swift", 5, At::Start, &["guard ", "extension ", "@State", "@objc", "@available", "@MainActor", "@Environment", "@Test func", "import Foundation", "import SwiftUI", "import UIKit", "import XCTest", "import Testing", "public func", "private func",
        "static func", "override func", "mutating ", "init(", "#expect(", "public var", "private var", "private let", "static let", "public init", "public struct", "nonisolated", "case ."]),
    ("swift", 2, At::Start, &["func ", "let ", "var ", "struct ", "if let ", "enum ", "protocol ", "@"]),
    ("swift", 3, At::In, &["func ", ": String", ": Int", ": Bool", ": Double", ": some View", " -> Bool", " -> String", "XCTAssert", "guard let", "if let ", "try await", "\\(", "= .", " throws", ": [String", "String?"]),
    ("swift", 2, At::In, &["(.", "nil", " in "]),
    ("swift", 2, At::End, &[" in"]),
    ("sql", 4, At::Start, &["SELECT ", "INSERT ", "UPDATE ", "CREATE TABLE", "CREATE INDEX", "ALTER ", "WHERE ", "FROM ", "select ", "GROUP BY", "ORDER BY", "LEFT JOIN", "JOIN ", "DELETE FROM", "DROP "]),
    ("diff", 9, At::Start, &["@@ ", "diff --git", "+++ ", "--- a/"]),
    ("lean", 5, At::Start, &["theorem ", "lemma ", "example ", "import Mathlib", "inductive ", "instance ", "namespace ", "rw [", "simp ", "simp_", "intro ", "exact ", "refine ", "obtain ", "rcases ", "noncomputable ", "calc", "induction ", "#eval", "/--"]),
    ("lean", 4, At::In, &[":= by", " ∀ ", " ∃ ", "∈", "→", "←", "↔", "⟨", " : ℕ", "Fin ", " := fun ", "⊢"]),
    ("lean", 1, At::Start, &["def ", "· ", "have "]),
    ("lua", 4, At::In, &["local function", " ~= ", "elseif ", "ipairs(", "pairs("]),
    ("lua", 2, At::Start, &["local ", "end", "--"]),
    ("gradle", 5, At::Start, &["implementation ", "implementation(", "testImplementation", "plugins {", "dependencies {", "repositories {", "mavenCentral()", "sourceCompatibility", "compileOnly", "annotationProcessor", "id '", "id(\"", "android {", "minSdk", "apply plugin", "tasks."]),
    ("asm", 5, At::Start, &["glabel ", "addiu ", "jal ", "jr ", ".section", ".globl", ".global", ".text", "lui ", "sw ", "lw ", "mov ", "push ", "nop", "stp ", "ldp ", "ldr ", "bl ", "call ", "endlabel "]),
    ("cmake", 5, At::Start, &["cmake_minimum", "project(", "add_executable", "add_library", "target_", "find_package", "endif()", "endif ()", "set(CMAKE", "message(", "option(", "include(", "set_target", "elseif(", "set(", "set_property", "if(", "endforeach(", "foreach(", "list(", "string(", "endfunction(", "check_", "cmake_", "macro(", "endmacro("]),
    ("dockerfile", 5, At::Start, &["FROM ", "RUN ", "COPY ", "WORKDIR ", "ENTRYPOINT ", "CMD [", "EXPOSE "]),
];

/// The languages that end their lines with `;`, always or nearly so.
const SEMICOLONS: &[&str] = &["rust", "cpp", "java", "javascript", "typescript", "css", "sql"];

/// `8bdc60: a9014ff4  stp x20, x19, [sp]`, `/* D15D4 150D15D4 00003025 */  or $a2, $zero`
fn is_asm(t: &str) -> bool {
    let hex = |s: &str| s.len() == 8 && s.bytes().all(|c| c.is_ascii_hexdigit());
    if let Some((a, b)) = t.strip_prefix("/*").and_then(|t| t.split_once("*/")) {
        return a.split_whitespace().count() > 1
            && a.split_whitespace().all(|w| w.len() > 3 && w.bytes().all(|c| c.is_ascii_hexdigit()))
            && !b.trim().is_empty();
    }
    // the number before it may be gone already
    let t = t.split_once(':').filter(|x| !x.0.is_empty() && x.0.bytes().all(|c| c.is_ascii_hexdigit())).map_or(t, |x| x.1.trim_start());
    let mut w = t.split_whitespace();
    w.next().is_some_and(hex)
        && w.next().is_some_and(|w| w.len() < 9 && w.starts_with(|c: char| c.is_ascii_lowercase()) && w.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.'))
}

/// `name: value`, `name = value`: the name and what parts them.
fn setting(t: &str) -> Option<(&str, char, &str)> {
    let n = t.find([':', '='])?;
    let (k, v) = (t[..n].trim_end(), t[n + 1..].trim());
    let ok = !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || "_-.\"".contains(c)) && !v.starts_with([':', '=']);
    ok.then(|| (k, t[n..].chars().next().unwrap(), v))
}

/// The language of a piece of code. None if it hardly looks like code.
pub fn lang(text: &str) -> Option<Named> {
    let mut n: Vec<(&str, i32)> = vec![];
    let mut add = |l: &'static str, p: i32| match n.iter_mut().find(|x| x.0 == l) {
        Some(x) => x.1 += p,
        None => n.push((l, p)),
    };
    let (mut looks, mut all, mut ends, mut mapped) = (0, 0, 0, 0);
    // a text or a comment over several lines
    let mut within: Option<&str> = None;
    for l in text.lines().filter(|l| !l.trim().is_empty()).take(80) {
        let l = &l[number(l).0..];
        let t = l.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(end) = within {
            within = within.filter(|_| !t.contains(end));
            continue;
        }
        if all == 0
            && let Some(p) = t.strip_prefix("#!").and_then(|p| p.rsplit('/').next())
            && let Some(l) =
                code::named(p.trim_start_matches("env ").split(' ').next().unwrap_or("").trim_end_matches(|c: char| c.is_ascii_digit() || c == '.'))
        {
            return Some(l);
        }
        let is = line(l);
        // here the code ends, and what follows may be in another language
        if t.starts_with("```") || is == Prose && looks > 0 && !l.starts_with([' ', '\t']) && !t.starts_with(['*', '|', '-', '+', '"']) {
            break;
        }
        all += 1;
        looks += matches!(is, Code | SureCode) as i32;
        for (open, end) in [("\"\"\"", "\"\"\""), ("'''", "'''"), ("/*", "*/")] {
            if t.starts_with(open) && !t[open.len()..].contains(end) {
                within = Some(end);
            }
        }
        // comments say nothing about the language, apart from their marks
        let comment =
            t.starts_with("//") && !t.starts_with("///") && !t.starts_with("//!") || t.starts_with("* ") || t.starts_with("/*") && !is_asm(t) || t == "*/";
        if t.starts_with("* @") {
            add("java", 1);
        }
        if comment {
            continue;
        }
        ends += t.ends_with(';') as i32;
        for (l, p, at, v) in SIGNS {
            let n = match at {
                At::Start => v.iter().any(|x| t.starts_with(x)) as i32,
                At::End => v.iter().any(|x| t.ends_with(x)) as i32,
                At::In => v.iter().filter(|x| t.contains(**x)).count().min(3) as i32,
            };
            if n > 0 {
                add(l, p * n);
            }
        }
        let starts = |v: &[&str]| v.iter().any(|x| t.starts_with(x));
        if t.ends_with(':') && starts(&["if ", "for ", "while ", "else", "try", "def ", "with ", "class ", "finally"]) && !t.contains("default") {
            add("python", 4);
        }
        if starts(&["import ", "from "]) && !t.ends_with([';', '{', '\'', '"']) && !t.contains(" from ") {
            add("python", if t.contains(" import ") { 4 } else { 1 });
        }
        if starts(&["int ", "char ", "float ", "double ", "unsigned ", "bool "]) && t.ends_with([';', '{', ')']) {
            add("cpp", 1);
        }
        if t.ends_with('{')
            && (t.starts_with("func ") && !t.contains("->") && !t.contains(": ")
                || starts(&["if ", "for ", "switch "]) && !t.contains('(') && l.starts_with('\t'))
        {
            add("go", 4);
        }
        // from, import, export: the name of a module in quotes
        if (starts(&["import ", "} from "]) || t.contains(" from ")) && t.trim_end_matches(';').ends_with(['\'', '"']) {
            add("javascript", 4);
        }
        // `Type name = value;`, `Type name;`, `for (Type name : all)`
        let mut w = t.trim_start_matches("for (").split(' ');
        if let (Some(a), Some(b), c) = (w.next(), w.next(), w.next())
            && a.starts_with(|c: char| c.is_ascii_uppercase())
            && a.chars().all(|c| c.is_alphanumeric() || "<>[]._,?".contains(c))
            && b.starts_with(|c: char| c.is_ascii_lowercase())
            && (c == Some("=") || c == Some(":") || c.is_none() && b.ends_with(';'))
        {
            add("java", 4);
        }
        // `X => value,` of a match
        if let Some((a, b)) = t.split_once(" => ")
            && !a.ends_with(')')
            && (b.ends_with([',', '{']))
            && (a.contains("::") || a.starts_with(['"', '\'', '_']) || a.bytes().all(|c| c.is_ascii_digit() || b" |".contains(&c)))
        {
            add("rust", 4);
        }
        // `Type::Name` is rare in C++, where a name before :: is that of a namespace
        if let Some(n) = t.find("::").filter(|_| !t.contains("std::")) {
            let word = t[..n].rsplit(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or("");
            add("rust", if word.starts_with(|c: char| c.is_ascii_uppercase()) { 3 } else { 1 });
        }
        if t.contains("self.") && (t.ends_with([';', '{']) || t.contains("&self.")) {
            add("rust", 3);
        }
        if t.starts_with("let ") && t.ends_with(';') || t.starts_with("for ") && t.contains(" in ") && t.ends_with('{') {
            add("rust", 2);
        }
        let shell = t.trim_start_matches("$ ");
        let first = shell.split(' ').next().unwrap_or("");
        let assigns = shell[first.len()..].trim_start().starts_with(['=', ':', '(', '{']);
        if COMMANDS.contains(&first) && !assigns && !t.ends_with([';', '{', ',']) || first.starts_with("./") || first.ends_with(".sh") {
            add("bash", if ["export", "set", "find", "source", "go", "node", "make"].contains(&first) { 2 } else { 4 });
        }
        if t.contains("${") {
            add(if t.contains('`') { "javascript" } else { "bash" }, 2);
        }
        if ["fi", "done", "esac"].contains(&t) {
            add("bash", 4);
        }
        // only values that JSON has: the others have names and calls there
        if t.starts_with('"')
            && let Some((_, v)) = t.split_once("\":")
        {
            let v = v.trim().trim_end_matches(',');
            let fits = v.starts_with(['"', '[', '{']) && !v.contains("\")") || v.parse::<f64>().is_ok() || ["true", "false", "null", ""].contains(&v);
            add("json", if fits { 4 } else { 1 });
        }
        if t.starts_with("- ") && !t.ends_with([';', '.', ',']) && l.starts_with(' ') {
            add("yaml", 1);
            mapped += 1;
        }
        if t.starts_with('<') && t[1..].starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c)) && (t.ends_with('>') || t.contains("=\"")) {
            add("html", 4);
        }
        if is_asm(t) || t.contains(", $zero") || t.contains("($sp)") || t.contains(", [sp") {
            add("asm", 6);
        }
        if t.starts_with('[') && t.ends_with(']') && !t.contains([',', '(', ' ']) && t.len() > 3 && !t[1..].starts_with(|c: char| c.is_ascii_digit()) {
            add("toml", 5);
        }
        if let Some((k, mark, v)) = setting(t.trim_start_matches("- ")) {
            mapped += 1;
            let value = v.starts_with(['"', '\'', '[', '{']) || ["true", "false"].contains(&v) || v.parse::<f64>().is_ok();
            match mark {
                '=' if value && !v.ends_with([';', '{', '(', ',']) && !t.ends_with('(') => add("toml", 2),
                ':' if v.ends_with(';') && !k.contains('.') && !v.contains(['(', '"']) && k.chars().all(|c| c.is_ascii_lowercase() || c == '-') => {
                    add("css", 4)
                }
                ':' if !t.ends_with([';', '{', ',', '(']) && !k.starts_with('"') && (v.is_empty() || t[k.len()..].starts_with(": ")) => add("yaml", 2),
                _ => {}
            }
        }
        if t.ends_with('{') && t.starts_with(['.', '#', ':']) && !t.contains('(') && !t.starts_with("#[") {
            add("css", 4);
        }
    }
    let of = |n: &[(&str, i32)], l: &str| n.iter().find(|x| x.0 == l).map_or(0, |x| x.1);
    // what is more than another language: its signs count for both
    let (js, java) = (of(&n, "javascript"), of(&n, "java"));
    let ts = of(&n, "typescript");
    if ts > 3 {
        n.iter_mut().filter(|x| x.0 == "typescript").for_each(|x| x.1 += js);
    } else if js > 0 {
        n.iter_mut().filter(|x| x.0 == "javascript").for_each(|x| x.1 += ts);
    }
    for x in n.iter_mut() {
        // the end of the lines tells two groups apart
        if ends > 1 && !SEMICOLONS.contains(&x.0) || ends == 0 && all > 7 && ["java", "cpp", "css"].contains(&x.0) {
            x.1 /= 2;
        }
        // names of settings are everywhere, also in code and in texts
        if ["yaml", "toml"].contains(&x.0) && mapped * 3 < all * 2 {
            x.1 /= 3;
        }
        if x.0 == "gradle" {
            x.1 += java / 2;
        }
    }
    // the first of the best
    let best = n.iter().copied().reduce(|a, b| if b.1 > a.1 { b } else { a }).unwrap_or(("", 0));
    match best {
        ("yaml", p) if p < 6 || looks > all / 2 => (looks * 3 > all).then(|| code::named("?")).flatten(),
        (l, p) if p >= 4 && (looks > 0 || p > 7) => code::named(l),
        // some single line in an output can always look like code
        _ if looks * 3 > all => code::named("?"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_and_prose() {
        for l in [
            "int32_t n_ctx = llama_n_ctx(ctx);",
            "    return x + 1",
            "#include <stdio.h>",
            "# define X 1",
            "def f(a, b):",
            "for i in range(10):",
            "std::vector<int> a;",
            "cmake -B build -DGGML_CUDA=ON",
            "git clone https://github.com/x/y",
            "\"name\": \"x\",",
            "let x = 5;",
            "// a comment in words",
            "}",
            "if (a == b) {",
            "pip install -r requirements.txt",
            "self.items.append(x)",
            "x.y = foo(bar)",
            "LLAMA_API void llama_free(struct llama_context * ctx);",
            "const t = (x) => x.text;",
            "    parser.add_argument('--x',",
            "if [ \"$DRY\" = 1 ]; then",
            "if ! ok; then echo no >&2; exit 1; fi",
            "  --dry) DRY=1 ;;",
            "fi",
        ] {
            assert!(matches!(line(l), Code | SureCode), "{l}: {:?}", line(l));
        }
        for l in [
            "This is a sentence about code.",
            "For example, use the server:",
            "if the user agrees, we go on",
            "The value is set to 5 = five; nothing else matters here at all.",
            "- a list item (with brackets)",
            "1. first step",
            "Return the value of the function when it is done.",
            "In two sentences: what is this text about?",
            "Use `foo()` to call it",
            "make sure that it works",
            "Let me check the import first, then the class.",
            "| a | b |",
            "from the start we knew this would happen",
        ] {
            assert!(!matches!(line(l), Code | SureCode), "{l}: {:?}", line(l));
        }
        assert_eq!(
            (number("  12: x").0, number("src/a.rs:7:let").0, number("12 apples").0, number("at 5: x").0, number("http://a.b:80 x").0),
            (5, 11, 0, 0, 0)
        );
    }

    #[test]
    fn languages() {
        let is = |s: &str, l: &str| assert!(lang(s).is_some_and(|g| g.1 == l), "{s}: {:?}", lang(s).map(|l| l.1));
        is("fn main() {\n    let mut x = 1;\n}", "rust");
        is("def f(x):\n    return self.x", "python");
        is("#include <a.h>\nstatic int f(void) {\n", "cpp");
        is("const a = await b();\nconsole.log(a)", "javascript");
        is(
            "for (uint32_t i = 0; i < cells.size(); ++i) {\n    if (cells.is_empty(i)) { continue; } // don't count\n    used++;\n}\n\nSo it counts the used ones.\n\n```\ndef used(cells):\n    return sum(1 for c in cells if c)\n",
            "cpp",
        );
        is("no_request() {\n  curl -s x | y\n}\nif [ -e a ]; then\n  one 12\nfi", "bash");
        is("cmake -B build\ncmake --build build", "bash");
        is("\"a\": 1,\n\"b\": 2", "json");
        is("  - tools.open({\n    title?: string,\n  }): Promise<{\n    id: string,", "typescript");
        assert!(lang("just some words\nand more of them").is_none());
    }

    /// How often the guess is right: LLAMATOP_SNIPS is a file with a line `["rust", "text"]` for each piece.
    #[test]
    #[ignore]
    fn known_pieces() {
        use std::collections::BTreeMap;
        let Ok(p) = std::env::var("LLAMATOP_SNIPS") else { return };
        // languages that share their colours
        let entry = |n: &str| code::named(n).map_or("none", |l| l.0.name());
        #[allow(clippy::type_complexity)]
        let mut m: BTreeMap<&str, (usize, usize, BTreeMap<&str, (usize, String)>)> = BTreeMap::new();
        for l in std::fs::read_to_string(p).unwrap().lines() {
            let (name, text): (String, String) = serde_json::from_str(l).unwrap();
            let g = lang(&text).map_or("text", |g| g.1);
            let want = entry(&name);
            let x = m.entry(code::named(&name).map_or("none", |n| n.1)).or_default();
            x.0 += 1;
            if entry(g) == want {
                x.1 += 1;
            } else {
                x.2.entry(g).or_insert((0, text)).0 += 1;
            }
        }
        for (l, (all, ok, no)) in m {
            let mut no: Vec<_> = no.into_iter().collect();
            no.sort_by_key(|x| std::cmp::Reverse(x.1.0));
            println!(
                "{l:<11} {:>5.1} % of {all}   {}",
                100.0 * ok as f64 / all as f64,
                no.iter().map(|x| format!("{} {}", x.0, x.1.0)).collect::<Vec<_>>().join(", ")
            );
            if std::env::var("LLAMATOP_SHOW").is_ok_and(|s| s == l) {
                no.iter().for_each(|x| println!("----- {}\n{}", x.0, x.1.1));
            }
        }
    }
}
