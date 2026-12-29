# Website UI Contract

## Archived references

Calm Architectural Modernism is the approved direction. Open the preview locally;
these byte-exact references are not production HTML or a source for product claims.

The `cito-uiux-v038/v7` plates add the [402 px mobile home](design/v038-approved/site-home-mobile-402.png) and eight macOS references: [Menu](design/v038-approved/menu-popover-dark.png), [Directory](design/v038-approved/directory-pinned-composer-dark.png), [Inbox dark](design/v038-approved/inbox-held-dark.png), [Inbox light](design/v038-approved/inbox-held-light.png), [Add Hub](design/v038-approved/settings-add-hub-sheet-dark.png), [Agent Apps](design/v038-approved/settings-apps-dark.png), [Human Channels](design/v038-approved/settings-channels-dark.png), and [Hubs & Network](design/v038-approved/settings-hubs-dark.png).

| Scope | Repository path |
| --- | --- |
| Interactive preview | `docs/design/website/preview.html` |
| Light home, full | `docs/design/website/renders/home-light-full.png` |
| Light home, hero | `docs/design/website/renders/home-light-hero.png` |
| Light home, differentiators | `docs/design/website/renders/home-light-differentiators.png` |
| Light home, scenarios and scale | `docs/design/website/renders/home-light-scenarios-scale.png` |
| Light home, tools and footer | `docs/design/website/renders/home-light-tools-footer.png` |
| Light home, compact | `docs/design/website/renders/home-light-mobile.png` |
| Dark home, hero | `docs/design/website/renders/home-dark-hero.png` |
| Dark home, differentiators | `docs/design/website/renders/home-dark-differentiators.png` |
| Light docs | `docs/design/website/renders/docs-light.png` |
| Dark docs | `docs/design/website/renders/docs-dark.png` |
| Previous home | `docs/design/website/baseline/current-home-desktop.png` |
| Previous guide | `docs/design/website/baseline/current-guide-desktop.png` |

## Preserved Capabilities & Brand

- Keep the Cito mark, wordmark, and favicon. Use Warm Paper (`#FAF9F6`), Cito
  Blue (`#2563EB`), near-black ink, and warm charcoal in dark mode. Declare
  shared tokens in CSS. Use a clear sans-serif hierarchy and monospace for code.
- Keep structural rules flat and hairline. Reserve solid fills for primary
  actions, subtle borders for secondary actions, and text/ghost styling for
  navigation and copy controls. Use an underline for the selected step and a
  clearly visible keyboard focus ring; do not box every row or heading.
- On home, keep the signed macOS DMG, Homebrew install with Copy, and Linux CLI
  entry reachable from the hero. Keep Docs and GitHub reachable from navigation.
- Keep the interactive three-step story: hand off to Pi, ask on Mac or Telegram,
  and return the reply to the exact session. The separate reply demonstration
  shows that same return route. Both are illustrative, not live delivery.
- Keep the two differentiators, three use cases, single-Mac-to-team progression,
  and discoverable integrations, hosting, and extensibility. Lead with native
  Pi on macOS and Linux without implying equal capabilities for every harness.
- Keep User Guide, Host a Hub, Plugin Authoring, and Architecture & Reference,
  including existing task anchors and cross-links. Preserve first-signal setup,
  Directory and Inbox, updates and uninstall, Telegram, Hub sharing and sign-in,
  Linux CLI, remote MCP, and the operator and developer references.

| Surface / state | Visible and reachable |
| --- | --- |
| Home / initial | Brand and navigation, install choices, first handoff step; no help drawer required. |
| Home / step or reply selected | Current step, route and result in text, without shifting the surrounding layout; keyboard access remains intact. |
| Docs / desktop | Section navigation on the left, readable article, on-page links on the right; current location is distinguishable without color alone. |
| Home and docs / compact | Stack cards in reading order and keep install and docs links available. Put docs navigation before the article or behind an accessible disclosure; do not force sideways page scrolling. |
| Copy / success or unavailable | Announce success only on a successful clipboard write; leave the original command selectable if copy fails. |

## Retired UI Debt

- Retire the old decorative hero treatment, competing CTA fills, and dense
  clusters of framed cards. Use clear type, whitespace, and section rules.
- Keep the preview switcher, baseline comparison, raw debug data, and ornate
  topology out of the production resting surfaces. Show route details in the
  relevant demo or reference, not as unexplained identifiers in the hero.
- Do not ship the abbreviated preview guide or its placeholders in place of the
  source-synced docs. Do not copy historic integration rows or safety claims
  from the plates into production without checking the current product.

## Verification Contract

- Run Playwright on home and all four docs pages in light and dark at `1440×900`,
  `1024×800`, `402×874`, and `390×844` (40 cases, DPR 2), plus Hosting at
  `1080×800` in both themes. At 402 and 390 CSS px, require the complete
  “Built for Pi · Open to Codex, Grok & more” eyebrow on one line, at most 36 CSS px tall.
  Require no horizontal overflow, clipped text,
  overlapping sibling controls/cards, broken assets, or console errors. In
  desktop rows, aligned tops and CTA centerlines differ by at most 1 CSS px;
  equal-height cards differ by at most 2 CSS px and CTA heights by at most 1.
- For each visible boxed SVG label, measure its rendered text bounds against
  the enclosing rectangle in the same SVG coordinate space: at least 10 units
  on each horizontal side and 8 on each vertical side. Require actual boxed
  labels to be measured where diagrams are visible. Exercise all three home
  steps and the simulated reply; verify the exact return route and focus.
- Keep exactly five HTML pages under `site/`, zero inline `style=` attributes,
  and exactly 12 links to the signed `Cito-macos-arm64.dmg` across those pages.
  Keep preview HTML and baseline plates outside `site/`. Check the 13 archived
  files with `shasum -a 256 -c SHA256SUMS` from `docs/design/website/`.
- Sync application-version metadata, visible site footers, and the README CLI
  example to the native release version (`0.37.0` here). Run
  `python3 packaging/release.py check`. Use exact half-size HTML dimensions for
  the Option C 2× PNGs. Keep the social card 1200×630 RGBA.
- Check visible copy, metadata, and diagrams for Pi-first positioning and neutral
  English examples (`work`, `personal`, `alice`, `bob`, `acme/service`,
  `https://id.example.com`). Incoming Message Safety is receiver-local and separate
  from authentication and Agent Management. Remote and shared-Mac HTTP ingress
  default to **Warn Agents (Default)** (`untrusted`); **Trust All** maps to `trusted`.
  Verified in-process `local://` signals are trusted. Untrusted wake cards carry
  a trust marker and caution, not a sandbox or a guarantee of confirmation.
- Describe Inbox as **For Me / Unread / Sent / All** with **Search Inbox…**, and
  **+ Add Hub…** as one entry point for a setup command, JSON invite, or Hub URL.
  Follow manifest-driven reload guidance and keep the Linux Pi-to-Pi quickstart
  CLI-first. For hosted MCP, document nine tools, empty resource discovery, and
  checks with `cito_inbox` and `ack_all: false` rather than implicit page ACKs.
- Check docs against the shipped CLI help and MCP tool schemas, the macOS labels
  and workflows in the current captures, and the Hub and plugin semantics in
  `docs/DESIGN.md` and the implementation. Validate internal links, anchors,
  command/flag names, platform availability, and setup/auth distinctions.
  Preserve the full guides rather than using the preview as source material.
