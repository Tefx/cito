//! Pure Directory query grammar and ranking, independent of candidate sources.

use crate::core::identity::{canonical_node_id, human_handle, readable_alias};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::core) enum MatchTier {
    IdentityPrefix,
    Context,
    About,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::core) enum NodeAddress<'a> {
    Human(&'a str),
    Alias(&'a str, Option<&'a str>, &'a str),
    Canonical(String),
}

impl<'a> NodeAddress<'a> {
    fn parse(address: &'a str) -> Option<Self> {
        if let Some(handle) = human_handle(address) {
            return Some(Self::Human(handle));
        }
        if let Some((user, harness, prefix)) = readable_alias(address) {
            return Some(Self::Alias(user, harness, prefix));
        }
        canonical_node_id(address).ok().map(Self::Canonical)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::core) enum DirectoryToken<'a> {
    Address(Option<&'a str>, NodeAddress<'a>),
    Hub(&'a str),
    Host(&'a str),
    Field(&'static str, &'a str),
    ExactField(&'static str, &'a str),
    Text(&'a str),
}

impl<'a> DirectoryToken<'a> {
    fn parse(raw: &'a str, token: &'a str, known_hub: impl FnOnce(&str) -> bool) -> Self {
        if let Some(((hub, raw_value), (operator, value))) = raw
            .split_once(':')
            .zip(token.split_once(':'))
            .filter(|(_, (_, value))| !value.is_empty())
        {
            let facet = match operator {
                "hub" => Some(Self::Hub(raw_value)),
                "host" => Some(Self::Host(value)),
                "user" => Some(Self::Field("owner_user", value)),
                "repo" => Some(Self::Field("repo", value)),
                "harness" => Some(Self::Field("harness", value)),
                "is" => Some(Self::ExactField("harness", value)),
                "scope" => Some(Self::ExactField("scope", value)),
                _ => None,
            };
            // A pasted address wins on a configured Hub named after an operator.
            if (facet.is_none() || known_hub(hub)) && crate::plugins::validate_hub_name(hub) {
                if let Some(address) = NodeAddress::parse(value) {
                    return Self::Address(Some(hub), address);
                }
            }
            if let Some(facet) = facet {
                return facet;
            }
        }
        NodeAddress::parse(token).map_or(Self::Text(token), |address| Self::Address(None, address))
    }

    pub(in crate::core) fn hub(&self) -> Option<&'a str> {
        match *self {
            Self::Address(hub, _) => hub,
            Self::Hub(hub) => Some(hub),
            _ => None,
        }
    }

    pub(in crate::core) fn text(&self) -> Option<&'a str> {
        match *self {
            Self::Text(term) => Some(term),
            _ => None,
        }
    }

    // Hub constraints and text ranking are evaluated separately, before and
    // after per-row facet filtering, respectively.
    pub(in crate::core) fn matches_facets<'row>(
        &self,
        address: impl FnOnce(&NodeAddress<'_>) -> bool,
        host: impl FnOnce(&str) -> bool,
        field: impl FnOnce(&str) -> &'row str,
    ) -> bool {
        match self {
            Self::Address(_, target) => address(target),
            Self::Host(term) => host(term),
            Self::Field(key, term) => field(key).to_lowercase().contains(term),
            Self::ExactField(key, term) => field(key).eq_ignore_ascii_case(term),
            Self::Hub(_) | Self::Text(_) => true,
        }
    }
}

/// Preserve Hub spelling while borrowing case-folded terms for matching.
pub(in crate::core) fn directory_tokens<'a>(
    query: &'a str,
    folded_query: &'a str,
    known_hub: impl Fn(&str) -> bool,
) -> Vec<DirectoryToken<'a>> {
    query
        .split_whitespace()
        .zip(folded_query.split_whitespace())
        .map(|(raw, token)| DirectoryToken::parse(raw, token, &known_hub))
        .collect()
}

pub(in crate::core) fn enabled_hub<'a>(
    hubs: &'a [impl AsRef<str>],
    requested: &str,
) -> Option<&'a str> {
    let names = || hubs.iter().map(AsRef::as_ref);
    names().find(|&hub| hub == requested).or_else(|| {
        let mut matches = names().filter(|hub| hub.eq_ignore_ascii_case(requested));
        let hub = matches.next()?;
        matches.next().is_none().then_some(hub)
    })
}

pub(in crate::core) fn directory_hub_constraint<'a>(
    hubs: &'a [impl AsRef<str>],
    selected: Option<&str>,
    tokens: &[DirectoryToken<'_>],
) -> Result<Option<&'a str>, ()> {
    let mut target = None;
    for requested in selected
        .into_iter()
        .chain(tokens.iter().filter_map(DirectoryToken::hub))
    {
        let hub = enabled_hub(hubs, requested).ok_or(())?;
        if target.is_some_and(|previous| previous != hub) {
            return Err(());
        }
        target = Some(hub);
    }
    Ok(target)
}

fn boundary_prefix(field: &str, token: &str) -> bool {
    field.starts_with(token)
        || field.char_indices().any(|(offset, ch)| {
            !ch.is_alphanumeric() && field[offset + ch.len_utf8()..].starts_with(token)
        })
}

pub(in crate::core) fn rank_text<const P: usize, const I: usize, const C: usize>(
    terms: &[&str],
    primary: [&str; P],
    ids: [&str; I],
    context: [&str; C],
    about: &str,
    host_matches: impl Fn(&str) -> bool,
) -> Option<(MatchTier, Option<Range<usize>>)> {
    let primary = primary.map(str::to_lowercase);
    let ids = ids.map(str::to_lowercase);
    let context = context.map(str::to_lowercase);
    let about = about.to_lowercase();
    let mut tier = MatchTier::IdentityPrefix;
    let mut prose_match = None;
    for &term in terms {
        let matched = if let Some(id) = term.strip_prefix('#').filter(|id| !id.is_empty()) {
            if ids.iter().any(|field| boundary_prefix(field, id)) {
                MatchTier::IdentityPrefix
            } else if ids.iter().any(|field| field.contains(id)) {
                MatchTier::Context
            } else {
                return None;
            }
        } else if primary
            .iter()
            .chain(&ids)
            .any(|field| boundary_prefix(field, term))
        {
            MatchTier::IdentityPrefix
        } else if primary
            .iter()
            .chain(&ids)
            .chain(&context)
            .any(|field| field.contains(term))
            || host_matches(term)
        {
            MatchTier::Context
        } else if let Some(start) = about.find(term) {
            prose_match.get_or_insert(start..start + term.len());
            MatchTier::About
        } else {
            return None;
        };
        tier = tier.max(matched);
    }
    Some((tier, prose_match))
}

pub(super) fn about_snippet(about: &str, matched: Range<usize>) -> String {
    const WIDTH: usize = 64;
    // Walk original characters while counting the corresponding UTF-8 bytes
    // in the lowercased text. A lowercase expansion can span several bytes.
    let mut folded_offset = 0;
    let (mut before, mut through) = (0, 0);
    for ch in about.chars() {
        if folded_offset >= matched.end {
            break;
        }
        through += 1;
        folded_offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        before += usize::from(folded_offset <= matched.start);
    }
    let count = about.chars().count();
    let context = WIDTH.saturating_sub(through - before) / 2;
    let start = before
        .saturating_sub(context)
        .min(count.saturating_sub(WIDTH));
    let window: String = about.chars().skip(start).take(WIDTH).collect();
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        window.split_whitespace().collect::<Vec<_>>().join(" "),
        if start + WIDTH < count { "…" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_tokenizes_all_directory_facets() {
        use DirectoryToken::*;
        let query = " HUB:Work  host:Studio user:alice repo:acme/service harness:agent is:agent scope:self Review ";
        assert_eq!(
            directory_tokens(query, &query.to_lowercase(), |_| false),
            [
                Hub("Work"),
                Host("studio"),
                Field("owner_user", "alice"),
                Field("repo", "acme/service"),
                Field("harness", "agent"),
                ExactField("harness", "agent"),
                ExactField("scope", "self"),
                Text("review"),
            ]
        );
        assert_eq!(
            directory_tokens("host:@alice", "host:@alice", |_| false),
            [Host("@alice")]
        );
        assert_eq!(
            directory_tokens("Host:@Alice", "host:@alice", |h| h == "Host"),
            [Address(Some("Host"), NodeAddress::Human("alice"))]
        );
    }

    #[test]
    fn directory_hub_constraints_prefer_exact_names_and_reject_ambiguous_fallbacks() {
        let hubs = ["work", "Work", "personal"];
        let route = |selected, query: &str| {
            let folded = query.to_lowercase();
            let tokens =
                directory_tokens(query, &folded, |name| enabled_hub(&hubs, name).is_some());
            directory_hub_constraint(&hubs, selected, &tokens)
        };
        assert_eq!(route(Some("Work"), ""), Ok(Some("Work")));
        assert_eq!(route(None, "hub:Work Work:@alice"), Ok(Some("Work")));
        assert_eq!(
            route(None, "hub:PERSONAL personal:@alice"),
            Ok(Some("personal"))
        );
        assert_eq!(route(None, ""), Ok(None));
        assert_eq!(route(Some("Work"), "hub:work"), Err(()));
        assert_eq!(route(None, "hub:WORK"), Err(()));
        assert_eq!(route(None, "hub:disabled"), Err(()));
    }

    #[test]
    fn search_ranks_by_weakest_term_and_preserves_prose_offsets() {
        let about = format!("{}İ  Release notes{}", "-".repeat(70), "-".repeat(70));
        let rank = |terms: &[&str]| {
            rank_text(
                terms,
                ["Service—Review"],
                ["x-123"],
                ["/archive"],
                &about,
                |t| t == "studio",
            )
        };
        assert!(MatchTier::IdentityPrefix < MatchTier::Context);
        assert!(MatchTier::Context < MatchTier::About);
        assert_eq!(
            rank(&["review", "#123"]),
            Some((MatchTier::IdentityPrefix, None))
        );
        for term in ["view", "archive", "studio", "#23"] {
            assert_eq!(rank(&["review", term]), Some((MatchTier::Context, None)));
        }
        let (tier, snippet) = rank(&["review", "release"]).unwrap();
        assert_eq!(tier, MatchTier::About);
        let snippet = about_snippet(&about, snippet.unwrap());
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
        assert!(snippet.contains("İ Release notes"), "{snippet}");
        assert_eq!(rank(&["review", "#release"]), None);
    }
}
