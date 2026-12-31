fn math_symbol(command: &str) -> &str {
    match command {
        "\\alpha" => "α",
        "\\beta" => "β",
        "\\gamma" => "γ",
        "\\delta" => "δ",
        "\\epsilon" => "ϵ",
        "\\varepsilon" => "ε",
        "\\zeta" => "ζ",
        "\\eta" => "η",
        "\\theta" => "θ",
        "\\vartheta" => "ϑ",
        "\\iota" => "ι",
        "\\kappa" => "κ",
        "\\varkappa" => "ϰ",
        "\\lambda" => "λ",
        "\\mu" => "μ",
        "\\nu" => "ν",
        "\\xi" => "ξ",
        "\\omicron" => "ο",
        "\\pi" => "π",
        "\\varpi" => "ϖ",
        "\\rho" => "ρ",
        "\\varrho" => "ϱ",
        "\\sigma" => "σ",
        "\\varsigma" => "ς",
        "\\tau" => "τ",
        "\\upsilon" => "υ",
        "\\phi" => "ϕ",
        "\\varphi" => "φ",
        "\\chi" => "χ",
        "\\psi" => "ψ",
        "\\omega" => "ω",
        "\\Alpha" => "Α",
        "\\Beta" => "Β",
        "\\Gamma" => "Γ",
        "\\Delta" => "Δ",
        "\\Epsilon" => "Ε",
        "\\Zeta" => "Ζ",
        "\\Eta" => "Η",
        "\\Theta" => "Θ",
        "\\Iota" => "Ι",
        "\\Kappa" => "Κ",
        "\\Lambda" => "Λ",
        "\\Mu" => "Μ",
        "\\Nu" => "Ν",
        "\\Xi" => "Ξ",
        "\\Omicron" => "Ο",
        "\\Pi" => "Π",
        "\\Rho" => "Ρ",
        "\\Sigma" => "Σ",
        "\\Tau" => "Τ",
        "\\Upsilon" => "Υ",
        "\\Phi" => "Φ",
        "\\Chi" => "Χ",
        "\\Psi" => "Ψ",
        "\\Omega" => "Ω",
        "\\le" | "\\leq" => "≤",
        "\\ge" | "\\geq" => "≥",
        "\\ne" | "\\neq" => "≠",
        "\\approx" => "≈",
        "\\equiv" => "≡",
        "\\sim" => "∼",
        "\\simeq" => "≃",
        "\\cong" => "≅",
        "\\propto" => "∝",
        "\\pm" => "±",
        "\\mp" => "∓",
        "\\times" => "×",
        "\\div" => "÷",
        "\\cdot" => "·",
        "\\circ" => "∘",
        "\\oplus" => "⊕",
        "\\otimes" => "⊗",
        "\\odot" => "⊙",
        "\\perp" | "\\bot" => "⊥",
        "\\parallel" => "∥",
        "\\partial" => "∂",
        "\\nabla" => "∇",
        "\\infty" => "∞",
        "\\forall" => "∀",
        "\\exists" => "∃",
        "\\nexists" => "∄",
        "\\neg" | "\\lnot" => "¬",
        "\\land" | "\\wedge" => "∧",
        "\\lor" | "\\vee" => "∨",
        "\\in" => "∈",
        "\\notin" => "∉",
        "\\ni" | "\\owns" => "∋",
        "\\subset" => "⊂",
        "\\subseteq" => "⊆",
        "\\subsetneq" => "⊊",
        "\\supset" => "⊃",
        "\\supseteq" => "⊇",
        "\\cup" => "∪",
        "\\cap" => "∩",
        "\\setminus" => "∖",
        "\\emptyset" | "\\varnothing" => "∅",
        "\\to" | "\\rightarrow" => "→",
        "\\gets" | "\\leftarrow" => "←",
        "\\leftrightarrow" => "↔",
        "\\Rightarrow" | "\\implies" => "⇒",
        "\\Leftarrow" | "\\impliedby" => "⇐",
        "\\Leftrightarrow" | "\\iff" => "⇔",
        "\\mapsto" => "↦",
        "\\uparrow" => "↑",
        "\\downarrow" => "↓",
        "\\sum" => "∑",
        "\\prod" => "∏",
        "\\int" => "∫",
        "\\oint" => "∮",
        "\\dots" | "\\ldots" => "…",
        "\\cdots" => "⋯",
        "\\langle" => "⟨",
        "\\rangle" => "⟩",
        "\\lceil" => "⌈",
        "\\rceil" => "⌉",
        "\\lfloor" => "⌊",
        "\\rfloor" => "⌋",
        "\\Vert" | "\\lVert" | "\\rVert" | "\\|" => "‖",
        "\\vert" | "\\lvert" | "\\rvert" => "|",
        "\\{" | "\\lbrace" => "{",
        "\\}" | "\\rbrace" => "}",
        "\\_" => "_",
        "\\%" => "%",
        "\\#" => "#",
        "\\&" => "&",
        "\\$" => "$",
        "\\," | "\\:" | "\\;" | "\\ " | "\\quad" | "\\qquad" => " ",
        "\\!" => "",
        _ => command,
    }
}

fn math_alphabet(text: &str, command: &str) -> String {
    let alphabet = if command == "\\mathcal" {
        "𝒜ℬ𝒞𝒟ℰℱ𝒢ℋℐ𝒥𝒦ℒℳ𝒩𝒪𝒫𝒬ℛ𝒮𝒯𝒰𝒱𝒲𝒳𝒴𝒵"
    } else {
        "𝔸𝔹ℂ𝔻𝔼𝔽𝔾ℍ𝕀𝕁𝕂𝕃𝕄ℕ𝕆ℙℚℝ𝕊𝕋𝕌𝕍𝕎𝕏𝕐ℤ"
    };
    text.chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                alphabet.chars().nth((c as u8 - b'A') as usize).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

fn math_script(marker: &str, text: &str) -> String {
    let (plain, glyphs) = if marker == "^" {
        (
            "0123456789+-=()abcdefghijklmnopqrstuvwxyzABDEGHIJKLMNOPRTUVWβγδθφχ",
            "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖ𐞥ʳˢᵗᵘᵛʷˣʸᶻᴬᴮᴰᴱᴳᴴᴵᴶᴷᴸᴹᴺᴼᴾᴿᵀᵁⱽᵂᵝᵞᵟᶿᵠᵡ",
        )
    } else {
        (
            "0123456789+-=()aehijklmnoprstuvxβγρφχ",
            "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₐₑₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥₓᵦᵧᵨᵩᵪ",
        )
    };
    let rendered: Option<String> = text
        .chars()
        .map(|c| {
            plain
                .chars()
                .zip(glyphs.chars())
                .find_map(|(p, g)| (p == c).then_some(g))
        })
        .collect();
    rendered.unwrap_or_else(|| {
        if marker == "^" && text.chars().count() > 1 {
            format!("^({text})")
        } else {
            format!("{marker}{text}")
        }
    })
}

fn math_operand(text: String) -> String {
    if text.chars().count() > 1 {
        format!("({text})")
    } else {
        text
    }
}

struct Tex<'a>(&'a str);

impl<'a> Tex<'a> {
    fn token(&mut self) -> Option<&'a str> {
        let first = self.0.chars().next()?;
        let len = if let Some(rest) = self.0.strip_prefix('\\') {
            let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
            1 + if letters == 0 {
                rest.chars().next().map_or(0, char::len_utf8)
            } else {
                letters
            }
        } else {
            first.len_utf8()
        };
        let (token, rest) = self.0.split_at(len);
        self.0 = rest;
        Some(token)
    }

    fn sequence(
        &mut self,
        grouped: bool,
        depth: usize,
        fraction: bool,
        literal: bool,
    ) -> Option<(String, bool)> {
        let mut out = String::new();
        let mut fraction_start = None;
        let mut whitespace = String::new();
        while let Some(token) = self.token() {
            if token == "}" && grouped {
                return Some((out, fraction_start == Some(0)));
            }
            if !literal && !token.starts_with('\\') && token.chars().all(char::is_whitespace) {
                if !out.is_empty() {
                    whitespace.push_str(token);
                }
                continue;
            }
            let script = !literal && matches!(token, "^" | "_");
            let adjacent = !literal
                && whitespace.is_empty()
                && (token.starts_with(char::is_alphanumeric)
                    || token.starts_with('\\')
                        && math_symbol(token).starts_with(char::is_alphanumeric)
                    || matches!(
                        token,
                        "{" | "(" | "[" | "\\sqrt" | "\\frac" | "\\tfrac" | "\\dfrac"
                    ));
            if script || adjacent {
                if let Some(start) = fraction_start {
                    out.insert(start, '(');
                    out.push(')');
                }
            }
            if !script {
                out.push_str(&whitespace);
            }
            whitespace.clear();
            let start = out.len();
            fraction_start = self
                .atom(token, &mut out, depth, fraction, literal)?
                .then_some(start);
        }
        (!grouped).then_some((out, fraction_start == Some(0)))
    }

    fn argument(&mut self, depth: usize, fraction: bool, literal: bool) -> Option<String> {
        self.0 = self.0.trim_start();
        let token = self.token().filter(|&token| token != "}")?;
        let mut out = String::new();
        self.atom(token, &mut out, depth, fraction, literal)?;
        Some(out)
    }

    fn atom(
        &mut self,
        token: &str,
        out: &mut String,
        depth: usize,
        fraction: bool,
        literal: bool,
    ) -> Option<bool> {
        // Deep or unbalanced input stays readable as source, without unbounded recursion.
        if depth >= 64 {
            return None;
        }
        match token {
            "\\begin" | "\\end" | "\\matrix" | "\\pmatrix" | "\\bmatrix" | "\\Bmatrix"
            | "\\vmatrix" | "\\Vmatrix" | "\\cases" | "\\align" | "\\aligned" | "\\\\" => {
                return None
            }
            "{" => {
                let (text, bare_fraction) = self.sequence(true, depth + 1, fraction, literal)?;
                out.push_str(&text);
                return Some(bare_fraction);
            }
            "}" => return None,
            "^" | "_" if !literal => {
                let script = self.argument(depth + 1, fraction, false)?;
                out.push_str(&math_script(token, &script));
            }
            "\\frac" | "\\tfrac" | "\\dfrac" => {
                if fraction {
                    return None;
                }
                let numerator = self.argument(depth + 1, true, literal)?;
                let denominator = self.argument(depth + 1, true, literal)?;
                out.push_str(&math_operand(numerator));
                out.push('/');
                out.push_str(&math_operand(denominator));
                return Some(true);
            }
            "\\sqrt" => {
                if self.0.trim_start().starts_with('[') {
                    return None;
                }
                out.push('√');
                out.push_str(&math_operand(self.argument(
                    depth + 1,
                    fraction,
                    literal,
                )?));
            }
            "\\text" | "\\mathrm" | "\\operatorname" => {
                out.push_str(&self.argument(depth + 1, fraction, literal || token == "\\text")?);
            }
            "\\mathcal" | "\\mathbb" => {
                let operand = self.argument(depth + 1, fraction, literal)?;
                out.push_str(&math_alphabet(&operand, token));
            }
            "\\left" | "\\right" => {
                self.0 = self.0.trim_start();
                if let Some(rest) = self.0.strip_prefix('.') {
                    self.0 = rest;
                }
            }
            _ => out.push_str(math_symbol(token)),
        }
        Some(false)
    }
}

pub(super) fn unicode_math(source: &str) -> Option<String> {
    Tex(source)
        .sequence(false, 0, false, false)
        .map(|(text, _)| text)
}
