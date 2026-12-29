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

/// What stands before the code in listings: `12:`, `12|`, `src/a.rs:12:`. With the language that
/// the path tells.
pub fn number(s: &str) -> (usize, Option<&'static Lang>) {
    let lead = s.len() - s.trim_start().len();
    let r = &s[lead..];
    let digits = |r: &str| r.bytes().take_while(u8::is_ascii_digit).count();
    let n = digits(r);
    if (1..=7).contains(&n) {
        for sep in [":", "|", "→", "\t", " |", " │", "│"] {
            if r[n..].starts_with(sep) {
                return (lead + n + sep.len(), None);
            }
        }
        return (0, None);
    }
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
pub fn begins(text: &str) -> Option<bool> {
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

/// The language of a piece of code. None if it hardly looks like code.
pub fn lang(text: &str) -> Option<Named> {
    let mut n: [(&str, i32); 13] = ["rust", "python", "cpp", "javascript", "go", "bash", "json", "html", "sql", "java", "yaml", "diff", "lean"].map(|l| (l, 0));
    let mut add = |l: &str, p: i32| n.iter_mut().filter(|x| x.0 == l).for_each(|x| x.1 += p);
    let mut looks = 0;
    for l in text.lines().filter(|l| !l.trim().is_empty()).take(80) {
        let l = &l[number(l).0..];
        let t = l.trim();
        let is = line(l);
        // here the code ends, and what follows may be in another language
        if t.starts_with("```") || is == Prose && looks > 0 && !l.starts_with([' ', '\t']) {
            break;
        }
        looks += matches!(is, Code | SureCode) as i32;
        let starts = |v: &[&str]| v.iter().any(|x| t.starts_with(x));
        let has = |v: &[&str]| v.iter().filter(|x| t.contains(**x)).count() as i32;
        if starts(&["fn ", "pub fn", "pub(crate)", "impl ", "impl<", "let mut ", "#[", "pub struct", "use crate", "use std", "mod "]) {
            add("rust", 4);
        }
        add("rust", has(&["&mut ", "&self", "println!", ".unwrap()", "Some(", "&str", "Vec<", "-> Result", "match "]) * 2);
        if starts(&["def ", "elif ", "except", "from ", "import ", "with ", "print(", "@"]) && !t.ends_with(';') || t.starts_with("class ") && t.ends_with(':')
        {
            add("python", 3);
        }
        if t.ends_with(':') && starts(&["if ", "for ", "while ", "else", "try", "def ", "with "]) {
            add("python", 3);
        }
        add("python", has(&["self.", "None", "True", "False", " not in ", "__"]));
        if starts(&["#include", "#define", "#if", "#endif", "#pragma", "typedef ", "template", "namespace ", "struct ", "LLAMA_API", "extern ", "static "]) {
            add("cpp", 3);
        }
        add("cpp", has(&["std::", "->", "size_t", "int32_t", "uint", "nullptr", "NULL", "const char", "void ", "int ", "::", "bool ", "float "]));
        if t.contains("_t ") && t.ends_with([';', '{', ',', ')']) || starts(&["for (int ", "for (auto", "for (size_t"]) {
            add("cpp", 2);
        }
        if starts(&["int ", "void ", "bool ", "char ", "float ", "double ", "unsigned ", "auto ", "size_t "]) && t.ends_with([';', '{', ')']) {
            add("cpp", 3);
        }
        if starts(&["const ", "function ", "export ", "import {", "async function", "let ", "var "]) {
            add("javascript", 2);
        }
        add("javascript", has(&["=> ", "===", "console.log", "await ", "require(", "undefined", "document."]) * 2);
        if starts(&["func ", "package ", "type ", "defer ", "import ("]) {
            add("go", 3);
        }
        add("go", has(&[" := ", "err != nil", "fmt.", "chan "]) * 3);
        let first = t.trim_start_matches("$ ").split(' ').next().unwrap_or("");
        if COMMANDS.contains(&first) || t.starts_with("$ ") || first.starts_with("./") || t.starts_with("#!/bin") || first.ends_with(".sh") {
            add("bash", 4);
        }
        add("bash", has(&[" --", " && ", "$(", "${", " | "]));
        if t.starts_with('"') && t.contains("\":") {
            add("json", 4);
        }
        if t.starts_with('<') && t.ends_with('>') {
            add("html", 3);
        }
        if starts(&["SELECT ", "INSERT ", "UPDATE ", "CREATE TABLE", "ALTER ", "WHERE ", "FROM ", "select "]) {
            add("sql", 3);
        }
        if starts(&["public ", "private ", "protected ", "@Override", "package ", "fun ", "val "]) {
            add("java", 2);
        }
        add("java", has(&["System.out", "new ", "String "]));
        let key = t.trim_start_matches("- ").split(':').next().unwrap_or("");
        if key.len() < t.len() && !key.is_empty() && !t.ends_with([';', '{', ',']) && key.chars().all(|c| c.is_alphanumeric() || "_-".contains(c)) {
            add("yaml", 2);
        }
        if starts(&["@@ ", "diff --git", "+++ ", "--- a/"]) {
            add("diff", 8);
        }
        if starts(&["theorem ", "lemma ", "example ", "by ", "import Mathlib"]) {
            add("lean", 4);
        }
    }
    let best = *n.iter().max_by_key(|x| x.1)?;
    match best {
        // key: value is everywhere, also in texts
        ("yaml", p) if p < 6 || looks > 0 => (looks > 0).then(|| code::named("?")).flatten(),
        (l, p) if p >= 3 => code::named(l),
        _ if looks > 0 => code::named("?"),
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
        is("cmake -B build\ncmake --build build", "bash");
        is("\"a\": 1,\n\"b\": 2", "json");
        assert!(lang("just some words\nand more of them").is_none());
    }
}
