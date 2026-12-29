//! LaTeX math as one line of Unicode: "\frac{a}{b} \le x^{2}" -> "a/b ≤ x²". Never fails; what it
//! does not know stays as it is.

#[rustfmt::skip]
const SYMBOLS: &[(&str, &str)] = &[
    ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("epsilon", "ϵ"), ("varepsilon", "ε"), ("zeta", "ζ"), ("eta", "η"),
    ("theta", "θ"), ("vartheta", "ϑ"), ("iota", "ι"), ("kappa", "κ"), ("lambda", "λ"), ("mu", "μ"), ("nu", "ν"), ("xi", "ξ"), ("pi", "π"),
    ("varpi", "ϖ"), ("rho", "ρ"), ("varrho", "ϱ"), ("sigma", "σ"), ("varsigma", "ς"), ("tau", "τ"), ("upsilon", "υ"), ("phi", "ϕ"),
    ("varphi", "φ"), ("chi", "χ"), ("psi", "ψ"), ("omega", "ω"), ("Gamma", "Γ"), ("Delta", "Δ"), ("Theta", "Θ"), ("Lambda", "Λ"),
    ("Xi", "Ξ"), ("Pi", "Π"), ("Sigma", "Σ"), ("Upsilon", "Υ"), ("Phi", "Φ"), ("Psi", "Ψ"), ("Omega", "Ω"),
    ("sum", "∑"), ("prod", "∏"), ("coprod", "∐"), ("int", "∫"), ("iint", "∬"), ("iiint", "∭"), ("oint", "∮"), ("bigcup", "⋃"), ("bigcap", "⋂"),
    ("bigoplus", "⨁"), ("bigotimes", "⨂"), ("bigvee", "⋁"), ("bigwedge", "⋀"),
    ("le", "≤"), ("leq", "≤"), ("leqslant", "≤"), ("ge", "≥"), ("geq", "≥"), ("geqslant", "≥"), ("ne", "≠"), ("neq", "≠"), ("ll", "≪"), ("gg", "≫"),
    ("approx", "≈"), ("equiv", "≡"), ("sim", "∼"), ("simeq", "≃"), ("cong", "≅"), ("propto", "∝"), ("doteq", "≐"), ("coloneqq", "≔"),
    ("prec", "≺"), ("succ", "≻"), ("preceq", "⪯"), ("succeq", "⪰"), ("asymp", "≍"),
    ("in", "∈"), ("notin", "∉"), ("ni", "∋"), ("subset", "⊂"), ("supset", "⊃"), ("subseteq", "⊆"), ("supseteq", "⊇"), ("subsetneq", "⊊"),
    ("cup", "∪"), ("cap", "∩"), ("setminus", "∖"), ("emptyset", "∅"), ("varnothing", "∅"), ("sqcup", "⊔"), ("sqcap", "⊓"),
    ("forall", "∀"), ("exists", "∃"), ("nexists", "∄"), ("neg", "¬"), ("lnot", "¬"), ("land", "∧"), ("wedge", "∧"), ("lor", "∨"), ("vee", "∨"),
    ("top", "⊤"), ("bot", "⊥"), ("perp", "⊥"), ("vdash", "⊢"), ("models", "⊨"), ("therefore", "∴"), ("because", "∵"),
    ("to", "→"), ("rightarrow", "→"), ("longrightarrow", "⟶"), ("leftarrow", "←"), ("gets", "←"), ("leftrightarrow", "↔"), ("mapsto", "↦"),
    ("Rightarrow", "⇒"), ("implies", "⟹"), ("Longrightarrow", "⟹"), ("Leftarrow", "⇐"), ("impliedby", "⟸"), ("Leftrightarrow", "⇔"),
    ("iff", "⟺"), ("Longleftrightarrow", "⟺"), ("uparrow", "↑"), ("downarrow", "↓"), ("hookrightarrow", "↪"), ("nearrow", "↗"), ("searrow", "↘"),
    ("rightleftharpoons", "⇌"), ("leadsto", "⇝"), ("xrightarrow", "→"), ("xleftarrow", "←"),
    ("pm", "±"), ("mp", "∓"), ("times", "×"), ("div", "÷"), ("cdot", "·"), ("ast", "∗"), ("star", "⋆"), ("circ", "∘"), ("bullet", "•"),
    ("oplus", "⊕"), ("ominus", "⊖"), ("otimes", "⊗"), ("odot", "⊙"), ("dagger", "†"), ("ddagger", "‡"),
    ("infty", "∞"), ("partial", "∂"), ("nabla", "∇"), ("hbar", "ℏ"), ("ell", "ℓ"), ("Re", "ℜ"), ("Im", "ℑ"), ("aleph", "ℵ"), ("angle", "∠"),
    ("triangle", "△"), ("square", "□"), ("Box", "□"), ("blacksquare", "■"), ("qed", "∎"), ("checkmark", "✓"), ("degree", "°"), ("prime", "′"),
    ("imath", "ı"), ("jmath", "ȷ"), ("wp", "℘"), ("complement", "∁"),
    ("dots", "…"), ("ldots", "…"), ("cdots", "⋯"), ("vdots", "⋮"), ("ddots", "⋱"), ("dotsc", "…"), ("dotsb", "⋯"),
    ("langle", "⟨"), ("rangle", "⟩"), ("lfloor", "⌊"), ("rfloor", "⌋"), ("lceil", "⌈"), ("rceil", "⌉"), ("lbrace", "{"), ("rbrace", "}"),
    ("lbrack", "["), ("rbrack", "]"), ("vert", "|"), ("mid", "|"), ("lvert", "|"), ("rvert", "|"), ("Vert", "‖"), ("lVert", "‖"), ("rVert", "‖"),
    ("parallel", "∥"), ("backslash", "\\"), ("colon", ":"),
    ("quad", "  "), ("qquad", "    "), ("enspace", " "), ("thinspace", " "), ("space", " "),
];

/// Names that are written as they are.
#[rustfmt::skip]
const WORDS: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh", "log", "ln", "lg", "exp", "lim", "limsup", "liminf",
    "max", "min", "sup", "inf", "arg", "argmax", "argmin", "det", "dim", "ker", "deg", "gcd", "lcm", "hom", "Pr", "tr", "rank", "mod", "bmod", "sgn",
];
/// Take one argument and change nothing that a terminal can show.
#[rustfmt::skip]
const PLAIN: &[&str] = &[
    "text", "textbf", "textit", "textrm", "texttt", "textsf", "mbox", "hbox", "mathrm", "mathbf", "mathit", "mathsf", "mathtt", "mathfrak", "boldsymbol",
    "bm", "operatorname", "underbrace", "overbrace", "underline", "phantom", "tag", "emph", "mathop", "mathbin", "mathrel", "substack",
];
#[rustfmt::skip]
const NOTHING: &[&str] = &[
    "left", "right", "middle", "big", "Big", "bigg", "Bigg", "bigl", "bigr", "Bigl", "Bigr", "biggl", "biggr", "displaystyle", "textstyle", "scriptstyle",
    "limits", "nolimits", "nonumber", "notag", "hline", "centering", "hfill",
];
const ACCENTS: &[(&str, char)] = &[
    ("hat", '\u{302}'),
    ("widehat", '\u{302}'),
    ("bar", '\u{304}'),
    ("overline", '\u{305}'),
    ("tilde", '\u{303}'),
    ("widetilde", '\u{303}'),
    ("vec", '\u{20d7}'),
    ("dot", '\u{307}'),
    ("ddot", '\u{308}'),
    ("check", '\u{30c}'),
    ("breve", '\u{306}'),
];

const UP: (&str, &str) =
    ("0123456789+-=()abcdefghijklmnoprstuvwxyzABDEGHIJKLMNOPRTUVWαβγδεθφχ′∗∘", "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖʳˢᵗᵘᵛʷˣʸᶻᴬᴮᴰᴱᴳᴴᴵᴶᴷᴸᴹᴺᴼᴾᴿᵀᵁⱽᵂᵅᵝᵞᵟᵋᶿᵠᵡ′*°");
const DOWN: (&str, &str) = ("0123456789+-=()aehijklmnoprstuvxβγρφχ", "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₐₑₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥₓᵦᵧᵨᵩᵪ");

pub fn to_unicode(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut p = Parser { c: &c, i: 0 };
    let mut out = String::new();
    while p.i < c.len() {
        out.push_str(&p.group(0));
        // a closing brace too many
        p.i += 1;
    }
    out.trim_end().to_string()
}

struct Parser<'a> {
    c: &'a [char],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    /// Up to a closing brace, which is not used up, or the end.
    fn group(&mut self, depth: usize) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek().filter(|&c| c != '}') {
            let t = self.item(c, depth);
            if t.starts_with(' ') && out.ends_with(' ') && t.trim().is_empty() && t.len() == 1 {
                continue;
            }
            let twice = out.ends_with(' ') && !t.trim().is_empty();
            out.push_str(if twice { t.trim_start() } else { &t });
        }
        out
    }

    fn item(&mut self, c: char, depth: usize) -> String {
        self.i += 1;
        match c {
            '\\' => self.command(depth),
            '{' if depth < 40 => {
                let s = self.group(depth + 1);
                self.i += 1;
                s
            }
            '^' => script(&self.arg(depth), '^', UP),
            '_' => script(&self.arg(depth), '_', DOWN),
            '\'' => "′".into(),
            '&' => " ".into(),
            '~' | '\t' => " ".into(),
            c => c.into(),
        }
    }

    fn arg(&mut self, depth: usize) -> String {
        while self.peek() == Some(' ') {
            self.i += 1;
        }
        match self.peek() {
            None | Some('}') => String::new(),
            // nobody nests this deep, and each level takes room on the stack
            Some(c) if depth > 40 => {
                self.i += 1;
                c.into()
            }
            Some(c) => self.item(c, depth + 1),
        }
    }

    /// An argument in square brackets, if there is one.
    fn option(&mut self) -> Option<String> {
        if self.peek() != Some('[') {
            return None;
        }
        let end = self.c[self.i..].iter().take(200).position(|&c| c == ']')? + self.i;
        let s: String = self.c[self.i + 1..end].iter().collect();
        self.i = end + 1;
        Some(to_unicode(&s))
    }

    fn command(&mut self, depth: usize) -> String {
        let from = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        let name: String = self.c[from..self.i].iter().collect();
        if name.is_empty() {
            let Some(c) = self.peek() else { return "\\".into() };
            self.i += 1;
            return match c {
                '\\' => "  ".into(),
                ',' | ';' | ':' | ' ' | '>' => " ".into(),
                '!' | '(' | ')' | '[' | ']' => String::new(),
                '|' => "‖".into(),
                c => c.into(),
            };
        }
        let n = name.as_str();
        if let Some(s) = SYMBOLS.iter().find(|s| s.0 == n) {
            // the space that ends the name stays, it reads better: "α β"
            return s.1.into();
        }
        if WORDS.contains(&n) {
            // "\log n" keeps its space, "\log\log" gets one
            return if self.peek() == Some('\\') || self.peek().is_some_and(|c| c.is_alphanumeric()) { format!("{n} ") } else { n.into() };
        }
        if NOTHING.contains(&n) {
            if self.peek() == Some('.') {
                self.i += 1;
            }
            return String::new();
        }
        if let Some(a) = ACCENTS.iter().find(|a| a.0 == n) {
            let s = self.arg(depth);
            return match s.chars().count() {
                0 => s,
                1..=3 => s.chars().flat_map(|c| [c, a.1]).collect(),
                _ => format!("{n}({s})"),
            };
        }
        match n {
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let (a, b) = (self.arg(depth), self.arg(depth));
                format!("{}/{}", brackets(&a), brackets(&b))
            }
            "binom" | "dbinom" | "tbinom" => format!("C({}, {})", self.arg(depth), self.arg(depth)),
            "sqrt" => {
                let root = match self.option().as_deref() {
                    None => "√".into(),
                    Some("3") => "∛".into(),
                    Some("4") => "∜".into(),
                    Some(n) => script(n, '^', UP) + "√",
                };
                root + &brackets(&self.arg(depth))
            }
            "mathbb" => self.arg(depth).chars().map(double).collect(),
            "mathcal" | "mathscr" => self.arg(depth).chars().map(curly).collect(),
            "boxed" | "fbox" => format!("[ {} ]", self.arg(depth)),
            "pmod" => format!("(mod {})", self.arg(depth)),
            "not" => match self.arg(depth).as_str() {
                "=" => "≠".into(),
                "∈" => "∉".into(),
                s => format!("{s}\u{338}"),
            },
            "stackrel" | "overset" | "underset" => {
                let (a, b) = (self.arg(depth), self.arg(depth));
                format!("{b}{}", script(&a, if n == "underset" { '_' } else { '^' }, if n == "underset" { DOWN } else { UP }))
            }
            "color" | "label" | "hspace" | "vspace" => {
                self.arg(depth);
                String::new()
            }
            "textcolor" => {
                self.arg(depth);
                self.arg(depth)
            }
            "begin" => {
                let env = self.arg(depth);
                if env.starts_with("array") {
                    self.arg(depth);
                }
                match env.trim_end_matches('*') {
                    "cases" => "{ ".into(),
                    "pmatrix" => "( ".into(),
                    "bmatrix" => "[ ".into(),
                    "vmatrix" => "| ".into(),
                    _ => String::new(),
                }
            }
            "end" => match self.arg(depth).trim_end_matches('*') {
                "pmatrix" => " )".into(),
                "bmatrix" => " ]".into(),
                "vmatrix" => " |".into(),
                _ => String::new(),
            },
            _ if PLAIN.contains(&n) => self.arg(depth),
            _ => format!("\\{n}"),
        }
    }
}

/// Around anything that would read differently without them.
fn brackets(s: &str) -> String {
    let s = s.trim();
    let whole = s.starts_with('(') && s.find(')') == Some(s.len() - 1);
    if whole || s.chars().all(|c| c.is_alphanumeric() || "′.√∞∂".contains(c) || UP.1.contains(c) || DOWN.1.contains(c)) {
        s.into()
    } else {
        format!("({s})")
    }
}

fn script(s: &str, sign: char, map: (&str, &str)) -> String {
    let s = s.trim();
    let turn = |c: char| map.0.chars().position(|x| x == c).and_then(|i| map.1.chars().nth(i));
    let small: Option<String> = s.chars().filter(|c| *c != ' ').map(turn).collect();
    match small {
        Some(t) => t,
        None if s.chars().count() == 1 => format!("{sign}{s}"),
        None => format!("{sign}({s})"),
    }
}

fn double(c: char) -> char {
    match c {
        'C' => 'ℂ',
        'H' => 'ℍ',
        'N' => 'ℕ',
        'P' => 'ℙ',
        'Q' => 'ℚ',
        'R' => 'ℝ',
        'Z' => 'ℤ',
        '1' => '𝟙',
        'A'..='Z' => char::from_u32(0x1d538 + c as u32 - 'A' as u32).unwrap_or(c),
        _ => c,
    }
}

fn curly(c: char) -> char {
    match c {
        'B' => 'ℬ',
        'E' => 'ℰ',
        'F' => 'ℱ',
        'H' => 'ℋ',
        'I' => 'ℐ',
        'L' => 'ℒ',
        'M' => 'ℳ',
        'R' => 'ℛ',
        'A'..='Z' => char::from_u32(0x1d49c + c as u32 - 'A' as u32).unwrap_or(c),
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::to_unicode as u;

    #[test]
    fn formulas() {
        for (tex, want) in [
            (r"\frac{a}{b} \le x^{2}", "a/b ≤ x²"),
            (r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}", "x = (-b ± √(b² - 4ac))/2a"),
            (r"\sum_{i=1}^{n} i = \frac{n(n+1)}{2}", "∑ᵢ₌₁ⁿ i = (n(n+1))/2"),
            (r"\int_0^\infty e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2}", "∫₀^∞ e^(-x²) dx = √π/2"),
            (r"f: \mathbb{R}^n \to \mathcal{L}", "f: ℝⁿ → ℒ"),
            (r"\left( \hat{x} \right) \text{ if } x \neq 0", "( x̂ ) if x ≠ 0"),
            (r"O(n \log n) \quad \sqrt[3]{8}", "O(n log n)   ∛8"),
            (r"\begin{cases} 1 & x \in A \\ 0 \end{cases}", "{ 1 x ∈ A   0"),
            (r"a_{ij} + b_{q}", "aᵢⱼ + b_q"),
            (r"\unknown{x} \% \{1\}", r"\unknownx % {1}"),
        ] {
            assert_eq!(u(tex), want, "{tex}");
        }
    }

    #[test]
    fn broken_input() {
        for s in [r"\frac{a", r"\", "^", "_{", "}}}{", r"\sqrt[", r"\begin{", r"\left"] {
            u(s);
        }
        u(&"{".repeat(100_000));
        u(&r"\frac".repeat(20_000));
    }
}
