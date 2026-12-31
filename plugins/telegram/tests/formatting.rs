use super::*;
use crate::plugin::api::resolve;
use crate::plugin::delivery::delivery;
use crate::plugin::test_support::mock_delivery;
use std::io;
use std::time::Duration;

fn spans(text: &str, entities: &[MessageEntity]) -> Vec<(&'static str, String)> {
    let units: Vec<_> = text.encode_utf16().collect();
    for (i, e) in entities.iter().enumerate() {
        assert!(e.length > 0);
        for prior in &entities[..i] {
            assert!((prior.offset, Reverse(prior.length)) <= (e.offset, Reverse(e.length)));
            assert_ne!(
                (prior.kind.name(), prior.offset, prior.length),
                (e.kind.name(), e.offset, e.length)
            );
            if prior.kind.exclusive() || e.kind.exclusive() {
                assert!(prior.end() <= e.offset, "{prior:?} overlaps {e:?}");
            }
        }
    }
    entities
        .iter()
        .map(|e| {
            (
                e.kind.name(),
                String::from_utf16(&units[e.offset..e.end()]).unwrap(),
            )
        })
        .collect()
}

#[test]
fn expired_claim_precedes_table_rendering_and_reference_links_have_a_budget() {
    let body = format!(
        "| a | b |\n|---|---|\n|{}|b|\n{}",
        "x".repeat(65536),
        "|c|d|\n".repeat(150)
    );
    let (plain, entities) = render_bounded("sender", &body).unwrap();
    assert_eq!(plain, format!("sender\n\n{}", body.trim_end()));
    assert_eq!(spans(&plain, &entities), [("bold", "sender".to_owned())]);
    let mut req = mock_delivery(&body);
    req["claim_until_ms"] = json!(0);
    assert_eq!(
        delivery(&json!({}), &req, None)["error"],
        "Delivery reservation expired before send"
    );
    let body = format!(
        "{}\n\n[x]: https://example.com/{}",
        "[text][x] ".repeat(128),
        "a".repeat(3000)
    );
    let (text, entities) = render_message("sender", &body);
    assert_eq!(text.matches("text").count(), 128);
    assert!(entities.len() > 1 && entities.len() < 100);
    assert_eq!(
        resolve("localhost:443", Duration::ZERO).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
}

#[test]
fn renders_commonmark_with_utf16_offsets_and_bounded_links() {
    let (text, entities) = render_message("Cito · ℋ𝒮", concat!(
        "## Head\n\n", "ℋ😀 **bold** *élan* ~~old~~ snake_case_ident\n\n",
        "[web](https://example.com) [mail](mailto:alice@example.com) [tg](tg://resolve?domain=alice) ",
        "[relative](/docs) [bad](https://) [denied](ftp://example.com) [](http://example.com)",
    ));
    assert_eq!(text, "Cito · ℋ𝒮\n\nHead\n\nℋ😀 bold élan old snake_case_ident\n\nweb mail tg relative bad denied ");
    let expected = [
        ("bold", "Cito · ℋ𝒮"),
        ("bold", "Head"),
        ("bold", "bold"),
        ("italic", "élan"),
        ("strikethrough", "old"),
        ("text_link", "web"),
        ("text_link", "mail"),
        ("text_link", "tg"),
    ];
    assert_eq!(
        spans(&text, &entities),
        expected.map(|(kind, text)| (kind, text.to_owned()))
    );
    assert_eq!(
        entities[0].wire(),
        json!({"type":"bold","offset":0,"length":10})
    );
    assert_eq!(
        entities[2].wire(),
        json!({"type":"bold","offset":22,"length":4})
    );
    assert_eq!(entities[5].wire()["url"], "https://example.com");
}

#[test]
fn renders_lists_flat_quotes_tables_and_fences() {
    let (text, entities) = render_message(
        "Cito · sender",
        concat!(
            "- parent\n  - child\n  - sibling\n- last\n\n",
            "7. seventh\n   1. inner\n   2. next\n8. eighth\n\n",
            "> outer\n> > inner\n> > deep\n\n",
            "| 名 | Num |\n| :-- | --: |\n| ℋ𝒮 | `1` |\n| **a** | 1234 |\n\n",
            "```r!uét_s+#.-abcdefghijklmnopqrstuvwxyz987654321 extra\nlet x = 0;\n```\n\n",
            "```!?\nno language\n```\n\n",
            "```\nplain\n```\n\n",
            "    indented\n",
        ),
    );
    assert_eq!(
        text,
        concat!(
            "Cito · sender\n\n• parent\n  • child\n  • sibling\n• last\n\n",
            "7. seventh\n  1. inner\n  2. next\n8. eighth\n\n",
            "outer\n\ninner\ndeep\n\n",
            "名 |  Num\nℋ𝒮 |    1\na  | 1234\n\n",
            "let x = 0;\n\nno language\n\nplain\n\nindented\n",
        )
    );
    let expected = [
        ("bold", "Cito · sender"),
        ("blockquote", "outer\n\ninner\ndeep"),
        ("pre", "名 |  Num\nℋ𝒮 |    1\na  | 1234"),
        ("pre", "let x = 0;\n"),
        ("pre", "no language\n"),
        ("pre", "plain\n"),
        ("pre", "indented\n"),
    ];
    assert_eq!(
        spans(&text, &entities),
        expected.map(|(kind, text)| (kind, text.to_owned()))
    );
    assert_eq!(
        entities[3].wire()["language"],
        "rut_s+#.-abcdefghijklmnopqrstuvw"
    );
    for i in [2, 4, 5, 6] {
        assert!(entities[i].wire().get("language").is_none());
    }
}

#[test]
fn aligns_table_dividers_in_display_columns() {
    // Only the fixed fixture alphabet is admitted by this column oracle.
    fn cell_columns(c: char) -> usize {
        match c {
            '名' | 'が' | 'か' | 'ぱ' | 'は' | '한' | '\u{1112}' => 2,
            '\u{3099}' | '\u{309A}' | '\u{0301}' | '\u{1161}' | '\u{11AB}' => 0,
            'é' | 'ℋ' | '𝒮' => 1,
            c if c.is_ascii_graphic() || c == ' ' => 1,
            _ => panic!("Unexpected table fixture character {c:?}"),
        }
    }
    let body = concat!(
        "| Left | Mid! | Rght | End |\n| :--- | :--: | ---: | --- |\n",
        "| 名 | e\u{0301} | ℋ𝒮 | x |\n| a | 名 | a | x |\n",
        "| が | ぱ | é | x |\n| か\u{3099} | は\u{309A} | e\u{0301} | x |\n",
        "| 한 | ABC | ABC | x |\n| \u{1112}\u{1161}\u{11AB} | ABC | ABC | x |\n",
        "| 👩‍💻 | ABC | ABC | x |"
    );
    let (text, entities) = render_message("sender", body);
    let (kind, table) = &spans(&text, &entities)[1];
    assert_eq!(*kind, "pre");
    assert_eq!(table.lines().count(), 8);
    for line in table.lines() {
        // The joined emoji occupies the same two columns as the ideograph.
        let line = line.replace("👩‍💻", "名");
        let dividers: Vec<_> = line
            .match_indices('|')
            .map(|(i, _)| line[..i].chars().map(cell_columns).sum::<usize>())
            .collect();
        assert_eq!(dividers, [5, 12, 19], "{line:?}");
    }
}

#[test]
fn splits_all_enclosing_entity_kinds_around_code_and_pre() {
    let (text, entities) = render_message("sender", "**one `ℋ😀` two**");
    assert_eq!(
        &spans(&text, &entities)[1..],
        [
            ("bold", "one ".into()),
            ("code", "ℋ😀".into()),
            ("bold", " two".into()),
        ]
    );
    assert_eq!(entities[2].length, 3);

    let (text, entities) = render_message(
        "sender",
        concat!(
            "# **same**\n\n",
            "> ~~*[before `x` after](https://example.com)*~~\n>\n",
            "> ```\n> block\n> ```\n>\n> end",
        ),
    );
    let highlighted = spans(&text, &entities);
    assert_eq!(
        highlighted
            .iter()
            .filter(|(k, s)| *k == "bold" && s == "same")
            .count(),
        1
    );
    for kind in ["italic", "strikethrough", "text_link"] {
        assert!(highlighted.contains(&(kind, "before ".into())));
        assert!(highlighted.contains(&(kind, " after".into())));
    }
    for (kind, snippet) in [
        ("blockquote", "before "),
        ("blockquote", " after\n\n"),
        ("blockquote", "\nend"),
        ("code", "x"),
        ("pre", "block\n"),
    ] {
        assert!(
            highlighted.contains(&(kind, snippet.into())),
            "missing {kind} {snippet:?}: {highlighted:?}"
        );
    }
}

#[test]
fn transpiles_tex_symbols_alphabets_and_all_or_nothing_scripts() {
    let (text, entities) = render_message(
        "Cito · sender",
        r"$\Delta \mathcal{H}_{\text{surface}} \le 0$; $\mathcal{U} \times \{D, S, E\}$; $x_{t+1}^2$; $\Pi_{\downarrow}$",
    );
    assert_eq!(
        text,
        "Cito · sender\n\nΔ ℋ_surface ≤ 0; 𝒰 × {D, S, E}; xₜ₊₁²; Π_↓"
    );
    assert_eq!(entities.len(), 1);
    for (tex, expected) in [
        (
            r"\alpha \Omega \varepsilon \varphi \vartheta \varrho",
            "α Ω ε φ ϑ ϱ",
        ),
        (
            r"\forall x \in \mathbb{R} \implies \langle x\rangle \neq \emptyset",
            "∀ x ∈ ℝ ⇒ ⟨ x⟩ ≠ ∅",
        ),
        (
            r"\mathcal{ABCDEFGHIJKLMNOPQRSTUVWXYZ}",
            "𝒜ℬ𝒞𝒟ℰℱ𝒢ℋℐ𝒥𝒦ℒℳ𝒩𝒪𝒫𝒬ℛ𝒮𝒯𝒰𝒱𝒲𝒳𝒴𝒵",
        ),
        (
            r"\mathbb{ABCDEFGHIJKLMNOPQRSTUVWXYZ}",
            "𝔸𝔹ℂ𝔻𝔼𝔽𝔾ℍ𝕀𝕁𝕂𝕃𝕄ℕ𝕆ℙℚℝ𝕊𝕋𝕌𝕍𝕎𝕏𝕐ℤ",
        ),
        (
            r"\text{snake_case}\quad\mathrm{d}x\,\operatorname{grad}",
            "snake_case dx grad",
        ),
        (
            r"\sqrt{x} + \sqrt{a+b} + \frac{a}{b} + \frac{a+b}{c-d}",
            "√x + √(a+b) + a/b + (a+b)/(c-d)",
        ),
        (r"x^{2↓} x_{iQ} x^{n+1} x_0 x^2", "x^(2↓) x_iQ xⁿ⁺¹ x₀ x²"),
    ] {
        assert_eq!(unicode_math(tex).as_deref(), Some(expected), "{tex}");
    }
}

#[test]
fn renders_display_math_separately_and_preserves_complex_tex() {
    let matrix = r"\begin{bmatrix}1 & 2 \\ 3 & 4\end{bmatrix}";
    assert_eq!(unicode_math(r"\frac{a}{b}c").as_deref(), Some("(a/b)c"));
    assert_eq!(
        unicode_math(r"{\frac{a}{b}}\alpha").as_deref(),
        Some("(a/b)α")
    );
    let nested = r"\frac{\frac{1}{2}}{3}";
    let (text, entities) = render_message(
        "Cito · sender",
        &format!("Before $$ {matrix} $$ after ${nested}$\n\n$$\\sqrt{{x}}$$\n\nDone"),
    );
    assert_eq!(
        text,
        format!("Cito · sender\n\nBefore \n\n{matrix}\n\n after {nested}\n\n√x\n\nDone")
    );
    assert_eq!(
        &spans(&text, &entities)[1..],
        [("pre", matrix.into()), ("code", nested.into())]
    );
    assert_eq!(entities[1].wire()["language"], "latex");
    for command in [
        r"\begin{align}",
        r"\end{align}",
        r"\matrix",
        r"\pmatrix",
        r"\bmatrix",
        r"\vmatrix",
        r"\cases",
        r"\align",
        r"a \\ b",
        r"\frac{1}{2+\sqrt{\frac12}}",
    ] {
        assert_eq!(unicode_math(command), None, "{command}");
    }
    assert_eq!(
        unicode_math(r"\frac12 + \frac34").as_deref(),
        Some("1/2 + 3/4")
    );
}

#[test]
fn chunks_pre_and_bold_at_the_last_eligible_line_break() {
    for body in [
        format!(
            "```rust\n{}\n{}\n{}\n```",
            "a".repeat(2100),
            "ℋ".repeat(500),
            "𝒮".repeat(2100)
        ),
        format!(
            "**{}\n{}\n{}**",
            "a".repeat(2100),
            "ℋ".repeat(500),
            "𝒮".repeat(2100)
        ),
    ] {
        let (text, entities) = render_message("Cito · sender", &body);
        let parts: Vec<_> = message_chunks(&text, &entities).collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.iter().map(|p| p.0).collect::<String>(), text);
        assert!(parts[0].0.ends_with(&format!("{}\n", "ℋ".repeat(500))));
        assert_eq!(parts[0].0.encode_utf16().count(), 2617);
        assert_eq!(parts[1].0.encode_utf16().count(), 4096);
        assert_eq!(parts[0].1[1].offset, 15);
        assert_eq!(parts[0].1[1].length, 2602);
        for (part, projected, _) in &parts[1..] {
            assert_eq!(projected.len(), 1);
            assert_eq!(projected[0].kind, parts[0].1[1].kind);
            assert_eq!(projected[0].offset, 0);
            assert_eq!(projected[0].length, part.encode_utf16().count());
        }
        for (part, projected, _) in parts {
            spans(part, &projected);
        }
    }
}

#[test]
fn chunk_boundaries_handle_scalar_and_line_edge_cases() {
    for (text, expected) in [
        (
            format!("{}\n{}", "a".repeat(2046), "b".repeat(2050)),
            vec![4096, 1],
        ),
        (
            format!("{}\n{}", "a".repeat(2047), "b".repeat(2049)),
            vec![2048, 2049],
        ),
        (format!("{}\nb", "a".repeat(4095)), vec![4096, 1]),
        (format!("{}😀", "a".repeat(4095)), vec![4095, 2]),
        (format!("{}😀", "a".repeat(4094)), vec![4096]),
        (
            format!("{}\n{}", "a".repeat(2047), "b".repeat(2048)),
            vec![4096],
        ),
        (String::new(), vec![]),
    ] {
        let parts: Vec<_> = text_chunks(&text, true).collect();
        assert_eq!(
            parts.iter().map(|(_, units)| *units).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            parts.iter().map(|(part, _)| *part).collect::<String>(),
            text
        );
    }
}

#[test]
fn chunk_projection_deduplicates_styles_that_clip_to_the_same_span() {
    let body = format!("# prefix **{}**", "a".repeat(4100));
    let (text, entities) = render_message("sender", &body);
    assert_eq!(entities.len(), 3);
    let parts: Vec<_> = message_chunks(&text, &entities).collect();
    assert_eq!(parts[1].1.len(), 1);
    assert_eq!(
        spans(parts[1].0, &parts[1].1),
        [("bold", parts[1].0.to_owned())]
    );
}

#[test]
fn sender_title_is_disambiguated_by_meaningful_host() {
    let sender = |from| sender_line(&from, Some(usize::MAX));
    assert_eq!(sender(json!({"title":"work"})), "work");
    assert_eq!(
        sender(json!({"title":"  work\nreview  ","host_name":"  desk.LoCaL  "})),
        "work review · desk"
    );
    assert_eq!(
        sender(json!({"title":"work at desk","host_name":"desk.local"})),
        "work at desk"
    );
    assert_eq!(
        sender(json!({"title":"\u{202e} \u{2066}","listener_id":"private"})),
        "Sender"
    );
    for host in [" ", "HUB.local", "local", "MAC", "\u{202e} mac\u{2069}"] {
        assert_eq!(sender(json!({"title":"work","host_name":host})), "work");
    }
    assert_eq!(
        sender(json!({"harness":"assistant","host_name":"desk.local"})),
        "assistant@desk"
    );
    assert_eq!(
        sender(json!({"harness":"assistant","host_name":"mac"})),
        "assistant"
    );
    assert_eq!(
        sender(json!({"listener_id":"c_0123456789abcdef"})),
        "Sender"
    );
    let safe = sender(
        json!({"title":format!("Work\n\u{202e}{}", "😀".repeat(100)),"host_name":"desk.local"}),
    );
    assert!(safe.starts_with("Work 😀") && safe.ends_with("… · desk"));
    assert!(safe.encode_utf16().count() <= 64);
    assert!(!safe.contains(['\n', '\u{202e}']));
}

#[test]
fn sender_preserves_full_device_names_across_label_fallbacks() {
    for device in [
        format!("runner-{}-alpha", "x".repeat(50)),
        format!("runner-{}-bravo", "x".repeat(50)),
        format!("{}a{}", "x".repeat(31), "y".repeat(31)),
        format!("{}b{}", "x".repeat(31), "y".repeat(31)),
        "😀".repeat(64),
        format!("{}.example.org", "x".repeat(60)),
    ] {
        for mut from in [
            json!({"title":format!("Review on {device}")}),
            json!({"title":"Review"}),
            json!({"harness":"assistant"}),
            json!({"user":"alice"}),
            json!({}),
        ] {
            from["host_name"] = json!(device);
            let units = device.encode_utf16().count();
            let label = sender_line(&from, Some(4096));
            assert!(label.contains(&device), "{label}");
            if from["title"].as_str().is_some_and(|s| s.contains(&device)) {
                assert_eq!(label, device, "Do not repeat part of a clipped host");
            }
            assert_eq!(sender_line(&from, Some(units)), device);
            from["host_name"] = json!(format!("{device}.LoCaL"));
            assert_eq!(sender_line(&from, Some(4096)), label);
        }
    }
}
