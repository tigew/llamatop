//! The marks that chat templates put around the parts of a conversation: `<|im_start|>user`,
//! `[INST]`, `<start_of_turn>`, `<｜Assistant｜>`, `<|channel|>analysis<|message|>` and so on.
//!
//! Programs that use the plain completion API send them in the prompt, and models write them into
//! the answer when the server does not know their template. Here they become the borders of parts.
//! Marks are read by what their names say, so those of new models mostly work too. What is not
//! understood stays in the text.

/// longest mark, in bytes
const LONGEST: usize = 72;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Does {
    /// a turn of this role begins
    Role(&'static str),
    /// a turn begins, and its role follows as text. The role if there is no such text.
    Head(&'static str),
    /// the name of a channel follows
    Channel,
    /// `<|open|>tag attributes<|sep|>`
    Open,
    Close,
    /// the end of such a name
    HeadEnd,
    Think,
    ThinkEnd,
    Call,
    CallEnd,
    /// between the name and the arguments of a call
    CallPart,
    /// what is before it was only a number
    NameNext,
    /// an id follows
    Id,
    Result,
    ResultEnd,
    /// the end of a part, the turn goes on
    PartEnd,
    /// the end of a turn
    End,
    Quote,
    /// means nothing for the reader
    Drop,
    /// not known
    Stray,
}
use Does::*;

#[derive(Debug)]
struct Tok {
    a: usize,
    b: usize,
    does: Does,
    /// without bars, so that it can also be a word of the text
    plain: bool,
}

/// Marks in other forms than `<name>`.
const ODD: [(&str, Does); 26] = [
    ("[INST]", Role("user")),
    ("[/INST]", Role("assistant")),
    ("[SYSTEM_PROMPT]", Role("system")),
    ("[/SYSTEM_PROMPT]", End),
    ("<<SYS>>", Role("system")),
    ("<</SYS>>", Role("user")),
    ("[AVAILABLE_TOOLS]", Role("tools")),
    ("[/AVAILABLE_TOOLS]", End),
    ("[MODEL_SETTINGS]", Role("settings")),
    ("[/MODEL_SETTINGS]", End),
    ("[TOOL_CALLS]", Call),
    ("[ARGS]", CallPart),
    ("[CALL_ID]", Id),
    ("[TOOL_RESULTS]", Result),
    ("[TOOL_CONTENT]", NameNext),
    ("[/TOOL_RESULTS]", ResultEnd),
    ("[THINK]", Think),
    ("[/THINK]", ThinkEnd),
    ("[gMASK]", Drop),
    ("]~!b[", Drop),
    ("]~b]", Head("")),
    ("[e~[", End),
    ("]<]minimax[>[", Drop),
    ("〈|EOS|〉", Drop),
    ("<PRE>", Role("before")),
    ("<SUF>", Role("after")),
];

/// `<name>` without bars. Everything else in this form is text.
fn plain(name: &str) -> Option<Does> {
    let n = name.split_once(':').map_or(name, |(a, b)| if matches!(a.trim_start_matches('/'), "seed" | "mm" | "minimax" | "atem") { b } else { a });
    let closes = name.starts_with('/');
    let n = n.trim_start_matches('/').trim_start_matches("｜DSML｜");
    Some(match (n, closes) {
        ("think" | "thinking", false) => Think,
        ("think" | "thinking", true) => ThinkEnd,
        ("tool_call" | "tool_calls" | "toolcalls" | "TOOLCALL" | "function_calls", c) => [Call, CallEnd][c as usize],
        ("tool_sep", false) => CallPart,
        ("tool_response" | "tool_responses" | "tool_result" | "tool_output" | "function_results" | "TOOL_RESPONSE", c) => [Result, ResultEnd][c as usize],
        ("start_of_turn" | "beginning_of_sentence" | "SPECIAL_10" | "SPECIAL_11" | "role", false) => Head(""),
        ("role", true) => HeadEnd,
        ("bos", false) => {
            if name.starts_with("seed") {
                Head("")
            } else {
                Drop
            }
        }
        ("end_of_turn" | "end_of_sentence" | "eos" | "SPECIAL_12" | "end_of_utterance", false) | ("s", true) => End,
        ("s" | "sop" | "begin_of_document", false) => Drop,
        ("system" | "user" | "assistant", true) => End,
        ("system", false) => Role("system"),
        ("user", false) => Role("user"),
        ("assistant", false) => Role("assistant"),
        ("fim_prefix", false) => Role("before"),
        ("fim_suffix", false) => Role("after"),
        ("fim_middle", false) => End,
        _ => return None,
    })
}

/// The marks without bars that models write into answers.
fn in_answers(does: Does, s: &str) -> bool {
    matches!(does, Think | ThinkEnd | Call | CallEnd | CallPart | Id)
        || matches!(s, "<start_of_turn>" | "<end_of_turn>" | "<seed:eos>" | "[e~[" | "]<]minimax[>[")
}

/// The role that a word of a template stands for.
fn role(w: &str) -> Option<&'static str> {
    Some(match w.to_lowercase().trim_matches(['"', ':']) {
        "system" => "system",
        "developer" => "developer",
        "user" | "human" | "userprompt" => "user",
        "assistant" | "model" | "ai" | "bot" | "chatbot" | "final" | "response" => "assistant",
        "tool" | "ipython" | "observation" | "function" | "tool_response" | "tool_result" | "tool_output" | "function_output" => "tool",
        "tools" | "tool_declare" | "tool-declare" | "available_tools" => "tools",
        "think" | "thinking" | "thought" | "analysis" | "reasoning" => "thinking",
        _ => return None,
    })
}

/// What a mark with bars does, by its name. `form`: '(' for `<|name>`, ')' for `<name|>`.
fn barred(name: &str, form: char) -> Does {
    if name == "\"" {
        return Quote;
    }
    let n = name.to_lowercase().replace(['▁', ':', '|', '-'], "_");
    let n = n.trim_end_matches("_opensource");
    let n = ["hy_", "ifm_", "plamo_"].iter().find_map(|p| n.strip_prefix(p)).unwrap_or(n);
    let ends = n.starts_with(['/']) || n.starts_with("end") || n.ends_with("_end") || form == ')';
    let n = n.trim_start_matches('/');
    let has = |l: &[&str]| l.iter().any(|x| n.contains(x));
    match n {
        "fim_prefix" | "fim_begin" => return Role("before"),
        "fim_suffix" | "fim_hole" => return Role("after"),
        "fim_middle" | "fim_end" => return End,
        "im_start" | "start_header_id" | "header_start" | "start_of_role" | "start" | "begin" | "role_start" | "start_of_turn" => return Head(""),
        "turn" if form == '(' => return Head(""),
        "start_of_turn_token" => return Drop,
        "end_header_id" | "header_end" | "end_of_role" | "im_middle" | "im_sep" | "message" | "role_sep" | "sep" | "content" | "content_text"
        | "content_xml" | "begin_content" => {
            return HeadEnd;
        }
        "start_text" | "end_text" | "start_response" | "end_response" | "constrain" => return Drop,
        "message_sep" | "content_model_end_sampling" | "return" | "call" | "calls" | "eom" | "eom_id" | "eot" | "eot_id" | "eos" | "turn" | "im_end" => {
            return End;
        }
        "open" => return Open,
        "close" => return Close,
        "startoftext" | "begin_of_text" | "begin_of_sentence" | "start_of_sentence" | "bos" => return Drop,
        "channel_end" => return PartEnd,
        "channel" | "channel_start" => return if ends { ThinkEnd } else { Channel },
        "inner_prefix" => return Think,
        "inner_suffix" => return ThinkEnd,
        "tools_prefix" => return Call,
        "tools_suffix" => return CallEnd,
        _ => {}
    }
    // pictures, sounds and quotes are part of a text
    if has(&["image", "vision", "video", "audio", "media", "cite", "patch", "pad", "reserved", "unused", "placeholder", "place_holder", "quad", "box", "ref"]) {
        return Stray;
    }
    if has(&["think"]) && !has(&["no_", "effort", "mode"]) {
        return if ends { ThinkEnd } else { Think };
    }
    // Kimi and Inkling write a name behind the role
    if let Some(r) = ["im_", "message_"].iter().find_map(|p| n.strip_prefix(p)).and_then(role) {
        return Head(r);
    }
    if has(&["tool", "function", "python_tag", "action"]) {
        let result = has(&["output", "response", "result"]);
        let last = n.rsplit('_').next().unwrap_or("");
        return match () {
            _ if has(&["argument"]) || matches!(last, "sep" | "args") => CallPart,
            _ if matches!(last, "name") || result && has(&["response_result"]) => NameNext,
            _ if last == "id" => Id,
            _ if result => [Result, ResultEnd][ends as usize],
            _ if has(&["list", "declare", "definition", "available", "tools_begin", "tools_end"]) || n == "tool" && form != ' ' => {
                if ends {
                    End
                } else {
                    Role("tools")
                }
            }
            _ if n == "tool" || n == "tool_token" => Role("tool"),
            _ => [Call, CallEnd][ends as usize],
        };
    }
    let bare = n.trim_start_matches("begin_").trim_start_matches("start_").trim_start_matches("end_of_").trim_start_matches("end_");
    let bare = ["_start", "_end", "_token"].iter().fold(bare, |b, x| b.trim_end_matches(x));
    match role(bare) {
        Some(_) if ends => End,
        Some(r) => Role(r),
        None if ends => End,
        None => Stray,
    }
}

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_-:/.▁|\"｜".contains(c)
}

/// The mark at the start of `s`: its length, what it does, and if it is one without bars.
fn mark(s: &str) -> Option<(usize, Does, bool)> {
    if let Some(o) = ODD.iter().find(|o| s.starts_with(o.0)) {
        return Some((o.0.len(), o.1, true));
    }
    let r = s.strip_prefix('<')?;
    let end = r.char_indices().take_while(|(i, _)| *i < LONGEST).find(|(_, c)| !is_name(*c)).filter(|(_, c)| *c == '>')?.0;
    let name = &r[..end];
    let bar = |c: char| c == '|' || c == '｜';
    let (a, b) = (name.starts_with(bar), name.len() > 1 && name.ends_with(bar));
    if !(a || b) || name.starts_with("/｜") || name.starts_with("｜DSML") {
        return plain(name).map(|d| (end + 2, d, true));
    }
    let n = name.trim_matches(bar);
    if !n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '"') {
        return None;
    }
    Some((
        end + 2,
        barred(
            n,
            if a && b {
                ' '
            } else if a {
                '('
            } else {
                ')'
            },
        ),
        false,
    ))
}

/// The length of a mark with bars at the start of `s`, for showing it.
pub fn barred_len(s: &str) -> Option<usize> {
    mark(s).filter(|m| !m.2).map(|m| m.0)
}

fn starts(s: &str) -> impl Iterator<Item = usize> + '_ {
    s.char_indices().filter(|(_, c)| matches!(c, '<' | '[' | ']' | '〈')).map(|c| c.0)
}

fn next(s: &str, from: usize) -> Option<Tok> {
    starts(&s[from..]).find_map(|i| mark(&s[from + i..]).map(|(n, does, plain)| Tok { a: from + i, b: from + i + n, does, plain }))
}

/// Where a mark may have begun that is not complete.
fn unfinished(s: &str) -> usize {
    let from = crate::code::floor(s, s.len().saturating_sub(LONGEST));
    let open = |r: &str| ODD.iter().any(|o| o.0.starts_with(r)) || r.strip_prefix('<').is_some_and(|r| r.chars().all(is_name));
    starts(&s[from..]).map(|i| from + i).find(|&i| open(&s[i..])).unwrap_or(s.len())
}

/// What a list of parts calls its parts.
pub trait Named {
    fn named(role: &str) -> Self;
}

impl Named for String {
    fn named(role: &str) -> String {
        role.to_string()
    }
}

/// Cuts a text that comes bit by bit into the parts of a conversation.
#[derive(Clone, Debug)]
pub struct Cutter {
    /// it is an answer: marks in quotes are text
    answer: bool,
    /// whose turn it is. Empty: not known
    turn: String,
    /// the part that is written now
    role: String,
    /// the last part of the list is this one
    open: bool,
    /// the text of a name after `Head`, `Channel`, `Open` or `Close`
    head: Option<(Does, String)>,
    /// the name of a called tool, for the start of its part
    tool: Option<String>,
    skip: bool,
    /// this turn had its thinking
    thought: bool,
    /// the end of the text, if it can be the start of a mark
    rest: String,
}

impl Cutter {
    /// For what a model writes, as `role`. `thought`: the thinking was before it.
    pub fn answer(role: &str, thought: bool) -> Self {
        Cutter { answer: true, turn: "assistant".into(), role: role.into(), open: false, head: None, tool: None, skip: false, thought, rest: String::new() }
    }

    pub fn push<R: Named>(&mut self, s: &str, out: &mut Vec<(R, String)>) {
        let mut text = std::mem::take(&mut self.rest) + s;
        self.rest = text.split_off(unfinished(&text));
        self.cut(&text, out);
    }

    /// Nothing follows.
    pub fn finish<R: Named>(&mut self, out: &mut Vec<(R, String)>) {
        let rest = std::mem::take(&mut self.rest);
        self.cut(&rest, out);
        if let Some((_, name)) = self.head.take().filter(|h| self.answer && role(h.1.trim()).is_none()) {
            self.write(&name, out);
        }
    }

    fn cut<R: Named>(&mut self, s: &str, out: &mut Vec<(R, String)>) {
        let (mut at, mut from) = (0, 0);
        while let Some(t) = next(s, from) {
            from = t.b;
            // what is before it can end a name, and then the mark means something else
            self.text(&s[at..t.a], out);
            at = t.b;
            if self.is_mark(&t, &s[t.a..t.b], out) {
                self.act(t.does, out);
            } else {
                self.text(&s[t.a..t.b], out);
            }
        }
        self.text(&s[at..], out);
    }

    /// The text of the open part.
    fn now<'a, R>(&self, out: &'a [(R, String)]) -> &'a str {
        out.last().filter(|_| self.open).map_or("", |l| l.1.as_str())
    }

    fn is_mark<R>(&self, t: &Tok, s: &str, out: &[(R, String)]) -> bool {
        if self.head.is_some() {
            return true;
        }
        let text = self.now(out);
        let line = text.rsplit('\n').next().unwrap_or("");
        let (blank, calling) = (text.trim().is_empty(), self.role == "tool call");
        if self.answer {
            let quoted = !calling && (line.matches('`').count() % 2 == 1 || text.matches("```").count() % 2 == 1);
            if quoted || t.plain && !in_answers(t.does, s) {
                return false;
            }
        }
        // a system prompt explains the marks, and users ask about them
        let writes = self.turn.is_empty() || self.turn == "assistant";
        match t.does {
            Stray => false,
            Think => writes && (!t.plain || blank),
            ThinkEnd => writes && (self.role == "thinking" || blank || !self.thought),
            Call => writes && (!t.plain || !calling && line.trim().is_empty()),
            CallEnd => calling || !t.plain,
            CallPart | Id => calling,
            NameNext => calling || self.role == "tool",
            Result => blank || self.turn.is_empty() || !t.plain && self.turn == "assistant",
            ResultEnd => self.role == "tool" || !t.plain,
            Quote => self.role.starts_with("tool"),
            _ => true,
        }
    }

    /// The next text is a new part.
    fn part(&mut self, role: &str) {
        self.role = role.into();
        self.open = false;
        self.tool = None;
    }

    fn begin_turn(&mut self, role: &str) {
        self.turn = if matches!(role, "thinking" | "tool call") { "assistant" } else { role }.into();
        self.thought = false;
        self.part(role);
    }

    fn act<R: Named>(&mut self, does: Does, out: &mut Vec<(R, String)>) {
        if let Some((kind, name)) = self.head.take() {
            match does {
                // a mark inside the name
                Drop | Stray | Quote => {
                    self.head = Some((kind, name + " "));
                    return;
                }
                _ => self.named(kind, name.trim(), does == Call, out),
            }
            if does == HeadEnd {
                return;
            }
        }
        match does {
            Role(r) => self.begin_turn(r),
            Head(_) | Channel | Open | Close => self.head = Some((does, String::new())),
            // GigaChat has the name of the role before the mark
            HeadEnd => {
                let name = self.now(out).trim().to_string();
                if (self.turn.is_empty() || self.role.is_empty()) && !name.contains('\n') && name.len() < 60 && !name.is_empty() {
                    out.pop();
                    self.named(Head(""), &name, false, out);
                }
            }
            Think => self.part("thinking"),
            ThinkEnd => {
                if self.role != "thinking" && !self.now(out).trim().is_empty() {
                    // the start was in the prompt
                    out.last_mut().unwrap().0 = R::named("thinking");
                }
                self.thought = true;
                self.turn = "assistant".into();
                self.part("assistant");
            }
            Call => {
                let tool = self.tool.take().filter(|_| !self.open);
                self.part("tool call");
                self.tool = tool;
            }
            CallEnd if self.role != "tool call" => {}
            CallEnd => self.part("assistant"),
            ResultEnd if self.role != "tool" => {}
            PartEnd => {
                let turn = self.turn.clone();
                self.part(&turn);
            }
            CallPart => self.write(" ", out),
            NameNext => {
                if self.open && self.now(out).len() < 80 {
                    out.pop();
                }
                self.open = false;
            }
            Id => self.skip = true,
            Result => self.part("tool"),
            ResultEnd => {
                if self.turn.is_empty() || self.answer {
                    self.turn = "assistant".into();
                }
                let turn = self.turn.clone();
                self.part(&turn);
            }
            End => {
                self.turn = if self.answer { "assistant" } else { "" }.into();
                let turn = self.turn.clone();
                self.part(&turn);
            }
            Quote => self.write("\"", out),
            Drop | Stray => {}
        }
        if !matches!(does, Id) {
            self.skip = false;
        }
    }

    /// A name is complete.
    fn named<R: Named>(&mut self, kind: Does, name: &str, calls: bool, out: &mut Vec<(R, String)>) {
        let first = name.split_whitespace().next().unwrap_or("");
        let attr = |k: &str| name.split_whitespace().find_map(|w| w.strip_prefix(k)).map(|v| v.trim_matches('"').to_string());
        match kind {
            Close => {
                if matches!(first, "think" | "response" | "call") {
                    self.thought |= first == "think";
                    self.part("assistant");
                }
            }
            Open => match first {
                "message" => self.begin_turn(attr("type=").as_deref().and_then(role).or(attr("role=").as_deref().and_then(role)).unwrap_or("")),
                "think" => self.part("thinking"),
                "response" => self.part("assistant"),
                "call" => {
                    self.part("tool call");
                    self.write(&attr("tool=").unwrap_or_default(), out);
                }
                "argument" => self.write(&format!("\n{}: ", attr("key=").unwrap_or_default()), out),
                _ => {}
            },
            _ => {
                let channel = kind == Channel;
                let known = match name.to_lowercase().as_str() {
                    "function call" => Some("tool call"),
                    "function result" => Some("tool"),
                    "function descriptions" => Some("tools"),
                    _ => role(first),
                };
                let to = attr("to=").filter(|t| !matches!(t.as_str(), "user" | "all"));
                let r = match (to.as_deref(), known) {
                    (Some("self"), _) => "thinking",
                    // the answer of a tool
                    (Some("assistant"), None) => "tool",
                    (Some("assistant"), Some(r)) => r,
                    (Some(_), _) => "tool call",
                    (None, Some("tools")) if channel && self.turn == "assistant" => "tool call",
                    (None, Some(r)) if !channel || self.turn == "assistant" => r,
                    (None, _) if channel => return,
                    (None, _) => match kind {
                        Head(d) if !d.is_empty() => d,
                        _ => &name[..crate::code::floor(name, 30)],
                    },
                };
                let r = r.to_string();
                if channel {
                    self.part(&r);
                } else {
                    self.begin_turn(&r);
                }
                self.tool = to.filter(|_| r == "tool call").or_else(|| (calls && known.is_none() && !name.is_empty()).then(|| name.to_string()));
            }
        }
    }

    fn text<R: Named>(&mut self, s: &str, out: &mut Vec<(R, String)>) {
        if s.is_empty() || self.skip {
            return;
        }
        let Some((kind, name)) = &mut self.head else { return self.write(s, out) };
        let lead = if name.trim().is_empty() { s.len() - s.trim_start().len() } else { 0 };
        let end = s[lead..].find('\n').map(|i| lead + i);
        name.push_str(&s[..end.unwrap_or(s.len())]);
        let kind = *kind;
        if let Some(e) = end {
            let name = self.head.take().unwrap().1;
            self.named(kind, name.trim(), false, out);
            self.write(&s[e + 1..], out);
        } else if name.len() > 200 {
            // that is no name
            let text = self.head.take().unwrap().1;
            self.write(&text, out);
        }
    }

    fn write<R: Named>(&mut self, s: &str, out: &mut Vec<(R, String)>) {
        if self.open {
            out.last_mut().unwrap().1.push_str(s);
            return;
        }
        let code = matches!(self.role.as_str(), "before" | "after");
        // no empty lines at the start of a part
        let s = if code { s } else { s.trim_start_matches('\n') };
        if s.is_empty() || !code && s.trim().is_empty() && (!self.answer || self.role == "tool call") {
            return;
        }
        let tool = self.tool.take().map_or(String::new(), |t| t + " ");
        out.push((R::named(&self.role), tool + s));
        self.open = true;
    }
}

/// A prompt that a chat template was applied to, as (role, text). None if it is another text.
pub fn split(text: &str) -> Option<Vec<(String, String)>> {
    if let Some(v) = by_names(text) {
        return Some(v);
    }
    let sure = [
        "[INST]",
        "<start_of_turn>",
        "<seed:bos>",
        "<beginning_of_sentence>",
        "]~b]",
        "<SPECIAL_11>",
        "<role>ASSISTANT</role>",
        "〈|EOS|〉",
        "<fim_prefix>",
        "<PRE>",
        "<|role_sep|>",
    ];
    let known = sure.iter().any(|s| text.contains(s));
    let mut at = 0;
    let barred = std::iter::from_fn(|| next(text, at).inspect(|t| at = t.b)).any(|t| !t.plain && matches!(t.does, Role(_) | Head(_) | Open));
    if !known && !barred {
        return None;
    }
    let has = |s: &str| text.contains(s);
    let (roles, tags, middle) = (has("<role>ASSISTANT</role>"), has("〈|EOS|〉"), has("<PRE>"));
    let mut out: Vec<(String, String)> = vec![];
    let mut c = Cutter { answer: false, turn: "system".into(), role: String::new(), ..Cutter::answer("", false) };
    let (mut at, mut from) = (0, 0);
    while let Some(t) = next(text, from) {
        from = t.b;
        let s = &text[t.a..t.b];
        // tags that are common words count only in the templates that have them
        let common = match s {
            "<role>" | "</role>" => !roles,
            "<system>" | "<user>" | "<assistant>" | "</system>" | "</user>" | "</assistant>" => !tags,
            _ => false,
        };
        c.text(&text[at..t.a], &mut out);
        at = t.b;
        if !common && c.is_mark(&t, s, &out) {
            c.act(t.does, &mut out);
        } else {
            c.text(s, &mut out);
        }
    }
    c.text(&text[at..], &mut out);
    let n = out.len();
    for (i, m) in out.iter_mut().enumerate() {
        if matches!(m.0.as_str(), "before" | "after") {
            if middle {
                m.1 = m.1.trim_end_matches("<MID>").to_string();
            }
            continue;
        }
        m.1 = m.1.trim().to_string();
        match m.0.as_str() {
            // some have no mark for the system prompt
            "" if i == 0 && n > 1 => m.0 = "system".into(),
            "system" if m.1.starts_with("<results>") => m.0 = "tool".into(),
            "" => m.0 = "prompt".into(),
            // functionary writes >>>name before each part
            "assistant" => {
                if let Some((name, rest)) = m.1.strip_prefix(">>>").and_then(|r| r.split_once('\n')) {
                    let rest = rest.to_string();
                    *m = if name == "all" { (m.0.clone(), rest) } else { ("tool call".into(), format!("{name} {rest}")) };
                }
                let llama = m.1.starts_with("{\"name\":") && m.1.ends_with('}') && (m.1.contains("\"parameters\":") || m.1.contains("\"arguments\":"));
                if llama || m.1.starts_with("<function=") || m.1.starts_with("<function name=") {
                    m.0 = "tool call".into();
                }
            }
            _ => {}
        }
    }
    out.retain(|m| !m.1.trim().is_empty());
    (!out.is_empty()).then_some(out)
}

/// Templates without marks: "User: …", an empty line or `<sep>`, "Assistant:".
fn by_names(text: &str) -> Option<Vec<(String, String)>> {
    let head = |s: &str| {
        let (w, _) = s.split_once(':').filter(|h| h.0.len() < 12)?;
        Some((role(w).filter(|r| matches!(*r, "system" | "user" | "assistant"))?, w.len() + 1))
    };
    let text = text.strip_prefix("<s>").unwrap_or(text);
    let sep = if text.contains("<sep>") { "<sep>" } else { "\n\n" };
    head(text)?;
    if head(text.rsplit(sep).next()?)?.0 != "assistant" {
        return None;
    }
    let mut out: Vec<(String, String)> = vec![];
    for p in text.split(sep) {
        match head(p) {
            Some((r, n)) => out.push((r.into(), p[n..].trim().into())),
            None => {
                let l = &mut out.last_mut()?.1;
                l.push_str(sep);
                l.push_str(p);
            }
        }
    }
    out.iter_mut().for_each(|m| m.1 = m.1.trim().into());
    let result = |s: &str| Some(s.strip_prefix("<tool_response>")?.strip_suffix("</tool_response>")?.trim().to_string());
    let call = |s: &str| Some(s.strip_prefix("<tool_call>")?.strip_suffix("</tool_call>")?.trim().to_string());
    for m in &mut out {
        if let Some(t) = result(&m.1) {
            *m = ("tool".into(), t);
        } else if let Some(t) = call(&m.1) {
            *m = ("tool call".into(), t);
        }
    }
    out.retain(|m| !m.1.is_empty() && m.1 != "<think>");
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(s: &str) -> String {
        split(s).map_or("-".into(), |v| v.iter().map(|m| format!("{}={}", m.0, m.1)).collect::<Vec<_>>().join("|"))
    }

    /// In one piece, and character by character.
    fn answer(s: &str) -> String {
        let run = |bits: &mut dyn Iterator<Item = String>| {
            let (mut c, mut out) = (Cutter::answer("assistant", false), Vec::<(String, String)>::new());
            bits.for_each(|b| c.push(&b, &mut out));
            c.finish(&mut out);
            out.iter().map(|m| format!("{}={}", m.0, m.1)).collect::<Vec<_>>().join("|")
        };
        let whole = run(&mut std::iter::once(s.to_string()));
        assert_eq!(whole, run(&mut s.chars().map(String::from)));
        whole
    }

    #[test]
    fn prompts_of_all_families() {
        let chat = "system=S|user=U|assistant=A|user=V";
        for (family, s) in [
            (
                "ChatML: Qwen, Hermes, SmolLM, LFM",
                "<|im_start|>system\nS<|im_end|>\n<|im_start|>user\nU<|im_end|>\n<|im_start|>assistant\nA<|im_end|>\n<|im_start|>user\nV<|im_end|>\n<|im_start|>assistant\n",
            ),
            (
                "Llama 3",
                "<|begin_of_text|><|start_header_id|>system<|end_header_id|>\n\nS<|eot_id|><|start_header_id|>user<|end_header_id|>\n\nU<|eot_id|><|start_header_id|>assistant<|end_header_id|>\n\nA<|eot_id|><|start_header_id|>user<|end_header_id|>\n\nV<|eot_id|><|start_header_id|>assistant<|end_header_id|>\n\n",
            ),
            (
                "Llama 4",
                "<|header_start|>system<|header_end|>\n\nS<|eot|><|header_start|>user<|header_end|>\n\nU<|eot|><|header_start|>assistant<|header_end|>\n\nA<|eot|><|header_start|>user<|header_end|>\n\nV<|eot|>",
            ),
            ("Llama 2", "<s>[INST] <<SYS>>\nS\n<</SYS>>\n\nU [/INST] A </s><s>[INST] V [/INST]"),
            ("Mistral", "<s>[SYSTEM_PROMPT]S[/SYSTEM_PROMPT][INST]U[/INST]A</s>[INST]V[/INST]"),
            ("Gemma 4", "<bos><|turn>system\nS<turn|>\n<|turn>user\nU<turn|>\n<|turn>model\nA<turn|>\n<|turn>user\nV<turn|>\n<|turn>model\n"),
            ("DeepSeek", "<｜begin▁of▁sentence｜>S<｜User｜>U<｜Assistant｜></think>A<｜end▁of▁sentence｜><｜User｜>V<｜Assistant｜><think>"),
            ("Phi 3, Zephyr", "<|system|>\nS<|end|>\n<|user|>\nU<|end|>\n<|assistant|>\nA<|end|>\n<|user|>\nV<|end|>\n<|assistant|>\n"),
            (
                "Phi 4",
                "<|im_start|>system<|im_sep|>S<|im_end|><|im_start|>user<|im_sep|>U<|im_end|><|im_start|>assistant<|im_sep|>A<|im_end|><|im_start|>user<|im_sep|>V<|im_end|><|im_start|>assistant<|im_sep|>",
            ),
            ("GLM", "[gMASK]<sop><|system|>\nS<|user|>\nU<|assistant|>\n<think></think>\nA<|user|>\nV<|assistant|>"),
            (
                "Kimi K2",
                "<|im_system|>system<|im_middle|>S<|im_end|><|im_user|>user<|im_middle|>U<|im_end|><|im_assistant|>assistant<|im_middle|>A<|im_end|><|im_user|>user<|im_middle|>V<|im_end|>",
            ),
            (
                "Granite",
                "<|start_of_role|>system<|end_of_role|>S<|end_of_text|>\n<|start_of_role|>user<|end_of_role|>U<|end_of_text|>\n<|start_of_role|>assistant<|end_of_role|>A<|end_of_text|>\n<|start_of_role|>user<|end_of_role|>V<|end_of_text|>",
            ),
            (
                "Command R",
                "<|START_OF_TURN_TOKEN|><|SYSTEM_TOKEN|>S<|END_OF_TURN_TOKEN|><|START_OF_TURN_TOKEN|><|USER_TOKEN|>U<|END_OF_TURN_TOKEN|><|START_OF_TURN_TOKEN|><|CHATBOT_TOKEN|><|START_RESPONSE|>A<|END_RESPONSE|><|END_OF_TURN_TOKEN|><|START_OF_TURN_TOKEN|><|USER_TOKEN|>V<|END_OF_TURN_TOKEN|>",
            ),
            ("MiniMax M2", "]~!b[]~b]system\nS[e~[\n]~b]user\nU[e~[\n]~b]ai\nA[e~[\n]~b]user\nV[e~[\n]~b]ai\n<think>\n"),
            (
                "Seed",
                "<seed:bos>system\nS<seed:eos><seed:bos>user\nU<seed:eos><seed:bos>assistant\nA<seed:eos><seed:bos>user\nV<seed:eos><seed:bos>assistant\n",
            ),
            (
                "Ling",
                "<role>SYSTEM</role>S<|role_end|><role>HUMAN</role>U<|role_end|><role>ASSISTANT</role>A<|role_end|><role>HUMAN</role>V<|role_end|><role>ASSISTANT</role>",
            ),
            (
                "GigaChat",
                "<s>system<|role_sep|>\nS<|message_sep|>\n\nuser<|role_sep|>\nU<|message_sep|>\n\nassistant<|role_sep|>\nA<|message_sep|>\n\nuser<|role_sep|>\nV<|message_sep|>\n\nassistant<|role_sep|>\n",
            ),
            ("Laguna", "〈|EOS|〉<system>S</system>\n<user>U</user>\n<assistant><think></think>A</assistant>\n<user>V</user>\n<assistant>"),
            (
                "Hunyuan",
                "<｜hy_begin_of_sentence:opensource｜>S<｜hy_User:opensource｜>U<｜hy_Assistant:opensource｜><think:opensource></think:opensource>A<｜hy_eos:opensource｜><｜hy_User:opensource｜>V<｜hy_Assistant:opensource｜>",
            ),
            ("RWKV", "System: S\n\nUser: U\n\nAssistant: A\n\nUser: V\n\nAssistant:"),
            ("Reka", "system: S<sep>human: U<sep>assistant: A<sep>human: V<sep>assistant: <think>\n"),
        ] {
            assert_eq!(prompt(s), chat, "{family}");
        }
        assert_eq!(prompt("<start_of_turn>user\nU<end_of_turn>\n<start_of_turn>model\n"), "user=U");
        assert_eq!(prompt("<|fim_prefix|>a = <|fim_suffix|>\nb<|fim_middle|>"), "before=a = |after=\nb");
        assert_eq!(prompt("<PRE> a <SUF> b <MID>"), "before= a |after= b ");
    }

    #[test]
    fn thinking_and_tools_in_prompts() {
        for (family, s) in [
            (
                "Qwen",
                "<|im_start|>assistant\n<think>\nT\n</think>\n\n<tool_call>\nf {}\n</tool_call><|im_end|>\n<|im_start|>user\n<tool_response>\nR\n</tool_response><|im_end|>\n<|im_start|>assistant\nA<|im_end|>",
            ),
            (
                "gpt-oss",
                "<|start|>assistant<|channel|>analysis<|message|>T<|end|><|start|>assistant to=f<|channel|>commentary <|constrain|>json<|message|>{}<|call|><|start|>f to=assistant<|channel|>commentary<|message|>R<|end|><|start|>assistant<|channel|>final<|message|>A<|end|>",
            ),
            (
                "DeepSeek",
                "<｜Assistant｜><think>T</think><｜tool▁calls▁begin｜><｜tool▁call▁begin｜>f<｜tool▁sep｜>{}<｜tool▁call▁end｜><｜tool▁calls▁end｜><｜end▁of▁sentence｜><｜tool▁output▁begin｜>R<｜tool▁output▁end｜>A<｜end▁of▁sentence｜>",
            ),
            (
                "Mistral",
                "<s>[INST][/INST][THINK]T[/THINK][TOOL_CALLS]f[CALL_ID]abc123def[ARGS]{}</s>[TOOL_RESULTS]abc123def[TOOL_CONTENT]R[/TOOL_RESULTS]A</s>",
            ),
            (
                "Kimi K2",
                "<|im_assistant|>assistant<|im_middle|><think>T</think><|tool_calls_section_begin|><|tool_call_begin|>f<|tool_call_argument_begin|>{}<|tool_call_end|><|tool_calls_section_end|><|im_end|><|im_system|>tool<|im_middle|>R<|im_end|><|im_assistant|>assistant<|im_middle|>A<|im_end|>",
            ),
            (
                "Solar",
                "<|begin|>assistant<|think|>T<|end|><|begin|>assistant<|tool_calls|><|tool_call:begin|>id1<|tool_call:name|>f<|tool_call:args|>{}<|tool_call:end|><|calls|><|begin|>tool<|tool_response|><|tool_response:begin|>id1<|tool_response:name|>f<|tool_response:result|>R<|tool_response:end|><|end|><|begin|>assistant<|content|>A<|end|>",
            ),
            (
                "Inkling",
                "<|message_model|><|content_thinking|>T<|end_message|><|message_model|>f<|content_invoke_tool_json|>{}<|end_message|><|message_tool|>f<|content_text|>R<|end_message|><|message_model|><|content_text|>A<|end_message|>",
            ),
        ] {
            assert_eq!(prompt(s), "thinking=T|tool call=f {}|tool=R|assistant=A", "{family}");
        }
        // a system prompt that explains the marks
        let s =
            "<|im_start|>system\nThink in <think></think>, call with\n<tool_call>\n{}\n</tool_call><|im_end|>\n<|im_start|>user\nwhat is <think>?<|im_end|>\n";
        assert_eq!(prompt(s), "system=Think in <think></think>, call with\n<tool_call>\n{}\n</tool_call>|user=what is <think>?");
    }

    #[test]
    fn answers() {
        assert_eq!(answer("<|channel|>analysis<|message|>T<|end|><|start|>assistant<|channel|>final<|message|>A<|return|>"), "thinking=T|assistant=A");
        assert_eq!(answer("<|channel|>commentary to=functions.f <|constrain|>json<|message|>{\"a\":1}<|call|>"), "tool call=functions.f {\"a\":1}");
        assert_eq!(answer("<|channel>thought\nT\n<channel|>A<turn|>"), "thinking=T\n|assistant=A");
        assert_eq!(answer("<|tool_call>call:f{a:<|\"|>b<|\"|>}<tool_call|>"), "tool call=call:f{a:\"b\"}");
        assert_eq!(answer("T</think>\n\nA"), "thinking=T|assistant=A");
        assert_eq!(answer("<|START_THINKING|>T<|END_THINKING|><|START_RESPONSE|>A<|END_RESPONSE|>"), "thinking=T|assistant=A");
        assert_eq!(answer("[THINK]T[/THINK]A"), "thinking=T|assistant=A");
        assert_eq!(answer("Let me look.\n<tool_call>\n{\"name\": \"f\"}\n</tool_call><|im_end|>"), "assistant=Let me look.\n|tool call={\"name\": \"f\"}\n");
        assert_eq!(answer("A<|im_end|>\n<|im_start|>user\nand now?<|im_end|>"), "assistant=A|user=and now?");
        assert_eq!(answer("A<|eot_id|>"), "assistant=A");
        // not marks
        for s in [
            "use `<|im_end|>` and `</think>`",
            "```\n<|im_start|>user\n<|im_end|>\n```\nso",
            "a <b> c </s> [x] Vec<T> a <| f |> b",
            "It is <think> 4</think>",
            "<|some_new_thing|>x",
            "cut <|im_en",
        ] {
            let want = if s.starts_with("It") { "thinking=It is <think> 4".into() } else { format!("assistant={s}") };
            assert_eq!(answer(s), want);
        }
    }

    #[test]
    fn other_texts_stay() {
        for s in [
            "",
            "fn main() { let x: Vec<T> = a <| b; }",
            "<html><s>old</s><role>admin</role><think>",
            "User: hi",
            "a\n\nUser: b",
            "x <|foo|> y",
            "[THINK] it over </s>",
            "Note: a\n\nassistant: b",
        ] {
            assert_eq!(split(s), None, "{s}");
        }
    }

    #[test]
    fn hostile() {
        let bits = [
            "<|",
            "|>",
            "<",
            ">",
            "im_start",
            "im_end",
            "channel",
            "message",
            "user",
            "assistant",
            "\n",
            " ",
            "é",
            "日",
            "｜",
            "▁",
            "tool_call",
            "/",
            "think",
            "[INST]",
            "[",
            "]",
            "]~b]",
            "`",
            "```",
            "open",
            "sep",
            "to=",
            "\"",
            "start",
            "role_sep",
            "<sep>",
            "User:",
            "\n\n",
            "tool_call_id",
            "a",
        ];
        let mut seed = 7u32;
        for n in 0..20000 {
            let s: String = (0..n % 30)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    bits[(seed >> 9) as usize % bits.len()]
                })
                .collect();
            split(&s);
            answer(&s);
        }
    }

    /// `LLAMATOP_TEMPLATES=folder cargo test template -- --nocapture --ignored` shows what becomes of rendered templates.
    #[test]
    #[ignore]
    fn show_folder() {
        let mut files: Vec<_> = std::fs::read_dir(std::env::var("LLAMATOP_TEMPLATES").unwrap()).unwrap().map(|f| f.unwrap().path()).collect();
        files.sort();
        for f in files {
            println!("## {}", f.file_stem().unwrap().to_string_lossy());
            let Some(v) = split(&std::fs::read_to_string(&f).unwrap()) else {
                println!("   NOT SPLIT");
                continue;
            };
            for (r, t) in v {
                let n = t.chars().count();
                let t: String = if n > 150 { t.chars().take(60).chain(" … ".chars()).chain(t.chars().skip(n - 60)).collect() } else { t };
                println!("   {r}: {t:?}");
            }
        }
    }
}
