# Localization

<!-- cspell:words L10N AREQ Hans langneg langid Nextra xcstrings ftl placeables placeable Weblate Crowdin unprefixed alsa subtags CLDR msgctxt msgid msgstr msgmerge Crockford procuces dystinct plugable hashlib unicodedata messageformat abcdefghjkmnpqrstvwxyz zbbz npsetxwa dmxx likelysubtags unmangled -->

**Status:** ◐ In progress. The Rust runtime `ah-l10n` (L10N.T5) is implemented; the
other surfaces are not. The plan is
[Localization milestones](../milestones/2026-12-10-Localization.milestones.org)
(namespace `L10N`).

## Overview

Agent Harbor's user interface is English only today. There is no localization runtime,
no message catalog and no locale setting. Several specs mention localization in passing
(the WebUI PRD, the WebUI testing architecture, the docs-site status file, the VS Code
extension PRD, the TUI colour theme) and the TUI has an unused `KeyboardLocalization`
stub. This spec is the one design for localization; each of those documents agrees with
it or links to it ([Related documents](#related-documents)).

The operator chose the target languages on 2026-12-10 (D-L10N-1 A, L10N-AREQ1), and on
2026-12-11 the message API (L10N-AREQ2, L10N-AREQ3) and the message format (D-L10N-4 C,
L10N-AREQ4). Four decisions are open: scope, quality bar, where the shared rules live,
and translation management. Each is recorded below as assumed, open: a proposal the
operator has not decided. The design is written on the proposed options, and every
design element that depends on one says so (`Assumes: D-L10N-2 A`). When the operator
answers, only the elements that name that decision change.

The decision IDs `D-L10N-2` to `D-L10N-6` are shared with the localization specs of
the other products written from the same decision record, so one answer from the
operator settles all of them.

## Authoritative Requirements

### L10N-AREQ1: English plus seven first-wave languages, right-to-left-ready layouts `[status:approved]`

_Source: operator, 2026-12-10, D-L10N-1 A._ ☐ Not implemented.

Agent Harbor's user interface is available in English and in the seven first-wave
languages: Simplified Chinese (`zh-Hans`), Japanese (`ja`), German (`de`), Spanish
(`es`), French (`fr`), Brazilian Portuguese (`pt-BR`) and Bulgarian (`bg`). Its layouts
work right to left, so Arabic can follow later without layout work.

The operator's words: "A first wave of zh-Hans, ja, de, es, fr and pt-BR, plus bg
(in-house review exists); layouts made RTL-ready while strings are extracted, with
Arabic later."

_Why:_ the operator's chosen first wave; Bulgarian because in-house review exists;
layouts are made right-to-left-ready in the pass that extracts strings, which touches
the same files, so Arabic later needs no second pass over them.

_Observed by:_ for each surface in scope ([D-L10N-2](#d-l10n-2-scope)) and each
first-wave locale, the [catalog checker](#catalog-checker) passes and choosing the
locale renders the surface in that language; under the right-to-left pseudo-locale
`ar-XB` the surface renders mirrored, without clipped or overlapping text, in the
screenshot run of L10N.T29; no file that uses the localization runtime keeps a
physical-direction layout utility ([Source-code checks](#source-code-checks)).

Which surfaces count as "the user interface" in this wave is
[D-L10N-2](#d-l10n-2-scope), not this requirement.

### L10N-AREQ2: Messages named by their source text or by a typed ID `[status:approved]`

_Source: operator, 2026-12-11._ ☐ Not implemented.

Code Agent Harbor owns names a translatable message in either of two forms: a
source-text form in the gettext manner (a `t!("…")` macro in Rust, a tagged template
`` t`…` `` in TypeScript), or a typed message ID. Both take named parameters, plural
selection by CLDR category and selection on other arguments (gender); the source-text
form also takes an optional disambiguating context (a typed ID is its own
disambiguation). The source-text form produces an ID derived from its text and context.
In each programming language both forms produce one message type, distinct from a plain
string, so the compiler refuses a plain string where a message is required and checks
every message's arguments.

The operator's words: "I imagine something like GetText with simple macros in all
languages (e.g. T"Some Text" in nim, with additional parameters where this makes
sense - handling conditional plurals, etc). We need the API to cover the state of the
art in software localization." and "I think we can potentially support both the string
literal forms and the ID-based scheme in the Nim macros. The string literal just
procuces an ID derived from the system. Type standard type checking and overloading
can handle this easily by giving the IDs a dystinct type".

_Why:_ gettext's simplicity in every language with the safety of typed IDs, and an API
that covers what the established systems cover (the message API survey of 2026-12-11).

_Observed by:_ in `ah-l10n` and in the WebUI module, one test program uses both forms,
including a plural and a gender selection in the source-text form, and renders both in
`en` and in a translated locale; a compile-fail test per language rejects a plain string
where a message is required, a misspelt argument in each form, and a source-text form
applied to a non-literal; the [catalog checker](#catalog-checker) fails on two literals
whose keys collide; and the extractor lists every literal with its text, context and
location ([Message API](#message-api-source-text-and-typed-ids)).

"An ID derived from the system" is read as derived from the source text plus its optional
context, as in IsoNim's localization spec.

Reusing a literal at several call sites does not make it a typed ID: the source-text
key already makes it one message, which is what "the string literal just produces an
ID" asks for. A typed ID is for meaning kept in sync independently of the English
wording, long or structured text, and key letters; different meanings of one English
text get different contexts ([Which form where](#message-api-source-text-and-typed-ids)).
_Source: project-management ruling D-L10N-REUSE, 2026-12-12, under the operator's
delegation of this spec's approval._

Platform-format surfaces keep their platforms' own APIs, several of which are already
source-text keyed (`vscode.l10n.t("…")`, Slint's `@tr("…")`, SwiftUI's
`LocalizedStringKey`); this requirement covers the code Agent Harbor's own runtimes
serve.

### L10N-AREQ3: One message API, with catalog backends selected at build time `[status:approved]`

_Source: operator, 2026-12-11; the second quote relayed by project management._ ☐
Not implemented.

The localization runtimes define the message API application code conforms to. Which
catalog backends resolve it (catalogs compiled into the binary or bundle, data files
loaded at run time, run-time overrides, lazily fetched per-locale assets) is chosen at
build time (Cargo features in Rust, the Vite plugin's configuration in TypeScript), never
at a call site, and backends are layered in a declared order. Build time here means what
compile time means in the Nim and GRIP specifications: chosen by build configuration,
never in application code.

The operator's words: "The backends can be plugable/configurable to some extend,
allowing compile-time generated tables, loading from run-time data files, etc" and, relayed
by project management, "Otherwise, the localization framework should be a bit like
chronicles and the GRIP's logging framework in the sense that it defines the API the
application code must conform to. This API can be handled by different backends selected
at compile-time."

_Why:_ storage and loading are a build's concern, not application code's, as in
nim-chronicles' sinks and GRIP's logging providers.

_Observed by:_ the TUI builds with the `static` provider alone and with `files` and
`static`, rendering the same text for every compiled message; the WebUI builds with every
locale compiled in (`static`) and with per-locale `assets`, rendering the same text; a
build without `static` (`source`) renders English; and a layering test shows a run-time
override beating a data file beating a compiled catalog
([Catalog providers](#catalog-providers-selected-at-build-time)).

### L10N-AREQ4: MessageFormat 2 in PO files, with Rust on Fluent until an MF2 crate exists `[status:approved]`

_Source: operator, 2026-12-11, D-L10N-4 C._ ☐ Not
implemented.

Code Agent Harbor owns writes its messages in Unicode MessageFormat 2, stored in gettext
PO files: a source-text message's PO context and `msgid` are its context and source text,
and a typed ID's PO context is the ID. Catalogs export to XLIFF 2. The Rust crates keep
Fluent for now, a split format, until a MessageFormat 2 crate exists. Platform-mandated
formats (VS Code NLS, Slint `.po`, Apple `.xcstrings`, Android `strings.xml`) stay.

The operator's decision, as option text: "C: B, but Rust keeps Fluent for now (split
format) until an MF2 crate exists", where B is "MessageFormat 2 messages in PO files
(msgctxt/msgid = context + source text, or the typed ID), XLIFF 2 export".

_Why:_ MessageFormat 2 is the Unicode standard (Stable since CLDR 47) that IsoNim and GRIP
use, PO is read by every translation tool, and gettext-style literals map onto PO
directly; Rust has no mature MessageFormat 2 crate yet.

_Observed by:_ the WebUI and Electron catalogs are `.po` files whose messages parse as
MessageFormat 2 and pass the [catalog checker](#catalog-checker); `just l10n-xliff-export`
writes XLIFF 2 that round-trips; the TUI's and the launcher's Rust catalogs are Fluent and
pass the same checker's Fluent rules; and no Fluent dependency is reachable from the
WebUI's bundle.

### L10N-AREQ5: Pseudo-locales behave the same in every product `[status:approved]`

_Source: project-management ruling D-L10N-PSEUDO, 2026-12-11, approved under the
operator's delegation of this spec's approval to project management ("You can consider
the spec approved after your own review")._ ◐ Implemented in `ah-l10n` and the Slint
launcher.

The `en-XA` and `ar-XB` pseudo-locales produce the same text in every product that
implements them, so one set of vectors checks all of them byte for byte. `en-XA` replaces
each ASCII letter by the look-alike of the shared character map and pads the whole
message (not each text run) with the shared filler, inside `[` and `]`. `ar-XB` wraps
each run of message text in U+202E … U+202C and isolates each placeholder in U+2068 …
U+2069, except in a message that is a lone placeholder, which stays bare, as Fluent
leaves it. The character map, the filler, the expansion rule and the vectors are those
`l10n/tools/l10n_vectors.py` writes to `l10n/pseudo-vectors.toml`; every product keeps a
byte-identical copy of that file.

The ruling's words: "pseudo-locales behave the same in every repo so the shared vectors
match byte for byte. en-XA pads the whole message, ar-XB wraps placeholders in FSI/PDI
isolates, and l10n_vectors.py's character map applies", and, on a lone placeholder:
"Keep the exemption: a message that is a lone placeholder stays bare in ar-XB, as Fluent
does, and the shared vector pins it ({$name} -> World)."

_Why:_ Agent Harbor, IsoNim and GRIP test their pseudo-locales against shared vectors,
which only works when the transforms are one rule.

_Observed by:_ `ah_l10n_pseudo_vectors` reproduces every vector of
`l10n/pseudo-vectors.toml` and its character map; `ah_l10n_vector_files_are_current`
fails when the committed file is not what the script writes.

## Decisions Needed

D-L10N-4 is decided and records its answer. The four other blocks are assumed, open:
the design assumes the option each marks **Proposed**. Nothing in this section is a
requirement until the operator decides it; the decided option then becomes an areq of
this spec, and the block records the answer and its date.

### D-L10N-2: Scope

> **Decision Needed:** D-L10N-2. _Assumed, open: the design assumes the recommended A; the operator has not decided (D-L10N-2)._ What gets translated now?
>
> - **A (Proposed):** the UI chrome now; docs and marketing copy later; the CLIs,
>   `--json` output, logs and `repro` stay English.
> - **B:** A, and the docs now.
> - **C:** B, and the CLIs.
>
> _Reason for A:_ localizing machine-readable output breaks scripts and agents; agents
> also read the CLIs' human-readable output.
>
> _Assumed by:_ [Surfaces in this wave](#surfaces-in-this-wave),
> [Never-localized outputs](#never-localized-outputs),
> [ah-l10n](#ah-l10n-rust) (the CLI is not a consumer),
> [Docs site and agent-harbor.com](#docs-site-and-agent-harborcom), and milestones
> L10N.T8, L10N.T9 and L10N.F5, which are `blocked` until this is answered.
>
> _Under the other options:_ B starts L10N.T8 and L10N.F5 (the docs site) now; C also
> localizes the CLIs' human-readable output and `--help` through `ah-l10n`, drops the CLI
> line from [Never-localized outputs](#never-localized-outputs), and pins the CLIs'
> golden tests to `AH_LOCALE=en`.
>
> B adds only the docs site, since A defers "docs and marketing copy" and B brings back
> only the docs; C adds the CLIs on top of B. No option covers agent-harbor.com's
> marketing copy, so L10N.T9 waits for a later marketing-copy decision under every
> option listed here.

### D-L10N-3: Quality bar

> **Decision Needed:** D-L10N-3. _Assumed, open: the design assumes the recommended A; the operator has not decided (D-L10N-3)._ Do AI translations ship as they are, marked "beta", or
> after native review?
>
> - **A (Proposed):** ship marked "beta" with a feedback link; native review for `bg`
>   now and for the others as reviewers appear; never machine-translate legal or
>   privacy pages.
> - **B:** ship as they are.
> - **C:** wait for native review.
>
> _Reason for A:_ it ships value now without presenting unreviewed text as final.
>
> _Assumed by:_ [Translation status and review](#translation-status-and-review),
> [Catalog checker](#catalog-checker) (the completeness rule),
> [WebUI](#webui) (the language picker's "beta" label), and the L10N.T25 milestones.
>
> _Under the other options:_ B drops the "beta" label and feedback link, keeping the
> recorded review status; C offers a locale only once its review is `native`, so the
> L10N.T25 catalogs still land but stay hidden until reviewed.

### D-L10N-4: Message format

> **Decided 2026-12-11: option C.** The operator chose "B, but Rust keeps Fluent for now
> (split format) until an MF2 crate exists", B being MessageFormat 2 messages in PO files
> with XLIFF 2 export. The answer is L10N-AREQ4 ([Authoritative Requirements](#authoritative-requirements));
> the options it chose among were A (Fluent everywhere), B (MessageFormat 2 in PO, XLIFF 2
> export) and C, as the decision record of 2026-12-11 posed them, not
> this block's earlier A and B (B was ICU MessageFormat). Design elements that assumed A
> now serve L10N-AREQ4:
> [Message format and message IDs](#message-format-and-message-ids),
> [Catalog layout](#catalog-layout), [Pseudo-locales](#pseudo-locales), the
> [runtimes](#runtimes-by-surface), the [Message API](#message-api-source-text-and-typed-ids),
> the [providers](#catalog-providers-selected-at-build-time) and the
> [Catalog checker](#catalog-checker). The platform-format surfaces (VS Code, Slint, Apple,
> Android) did not depend on it.

### D-L10N-5: Where the shared rules live

> **Decision Needed:** D-L10N-5. _Assumed, open: the design assumes the recommended A; the operator has not decided (D-L10N-5)._ Where do the rules shared by the products live?
>
> - **A (Proposed):** a shared organization policy (locale list, glossary,
>   never-localized outputs) that each product spec links.
> - **B:** each product spec alone.
>
> _Reason for A:_ one locale list and one glossary across five products.
>
> _Assumed by:_ [Locales](#locales), [Glossary and term base](#glossary-and-term-base)
> and [Never-localized outputs](#never-localized-outputs). Until the policy exists, those
> sections hold Agent Harbor's copy; under A they shrink to the Agent Harbor specifics and
> link the policy. Writing the policy is not part of this spec's plan.
>
> _Under the other option:_ B keeps those three sections in this spec permanently, and
> `l10n/locales.toml` and `l10n/glossary.toml` stay this repository's own.

### D-L10N-6: Translation management

> **Decision Needed:** D-L10N-6. _Assumed, open: the design assumes the recommended A; the operator has not decided (D-L10N-6)._ How are translations managed?
>
> - **A (Proposed):** catalogs in the repositories only for now, in a layout a
>   translation management system (Weblate, Crowdin) can read later.
> - **B:** Weblate now.
> - **C:** Crowdin now.
>
> _Reason for A:_ there are no reviewers yet (beyond `bg`'s in-house reviewer), and the
> layout stays compatible with either system.
>
> _Assumed by:_ [Catalog layout](#catalog-layout) (per-namespace files in path patterns a
> system's file masks can read: one PO file per locale against a template in TypeScript,
> `.ftl` and `.literals.ftl` per locale in Rust) and
> [Translation status and review](#translation-status-and-review) (review happens in
> pull requests).
>
> _Under the other options:_ B or C adds the chosen system's configuration, which reads
> the same file masks; review moves into that system, which commits catalogs back to
> the repository.

## Design

### Surfaces in this wave

Serves: L10N-AREQ1. Assumes: D-L10N-2 A.

| Surface                   | Source                                     | This wave                                 | Executor            |
| ------------------------- | ------------------------------------------ | ----------------------------------------- | ------------------- |
| WebUI                     | `webui/app`, `webui/shared`, `webui/admin` | localized                                 | cloud               |
| Electron shell            | `electron-app`                             | localized                                 | cloud               |
| VS Code extension         | `ide-plugins/vscode`                       | localized                                 | cloud               |
| TUI                       | `crates/ah-tui`                            | localized                                 | fleet               |
| Slint launcher and tray   | `crates/ah-background` (`ui/*.slint`)      | localized                                 | fleet               |
| macOS app                 | `apps/macos/AgentHarbor`                   | localized                                 | fleet (macOS)       |
| Android terminal          | `apps/android-terminal`                    | localized                                 | fleet (Android SDK) |
| Docs site                 | `apps/docs.agent-harbor.com`               | later (B or C: now)                       | cloud, then fleet   |
| agent-harbor.com          | `apps/agent-harbor.com`                    | later                                     | cloud               |
| CLI human-readable output | `crates/ah-cli` and the other binaries     | English (C: localized)                    | —                   |
| Machine-readable output   | everywhere                                 | never ([below](#never-localized-outputs)) | —                   |

"Fleet" marks work whose build needs more than a cloud container: the TUI and the Slint
launcher crates pull the gtk, alsa, onnx, whisper and tss `-sys` crates, the macOS app
needs Xcode and the Android terminal the Android SDK.

### Locales

Serves: L10N-AREQ1. Assumes: D-L10N-5 A for where the list is kept.

Locales are BCP 47 language tags ([RFC 5646](https://www.rfc-editor.org/rfc/rfc5646)).
The source locale is `en`. The first wave is `zh-Hans`, `ja`, `de`, `es`, `fr`, `pt-BR`
and `bg`. The pseudo-locales are `en-XA` and `ar-XB` ([Pseudo-locales](#pseudo-locales)).

The list is declared once in the repository, in `l10n/locales.toml`, from L10N-AREQ1:
the source locale, the first-wave locales, the pseudo-locales, the right-to-left
languages (`ar`, `fa`, `he`, `ur`, so Arabic needs no edit there) and each platform's
spelling of each tag. Nothing else lists locales. Each runtime discovers the locales it
can offer from the catalog files present ([Catalog layout](#catalog-layout)), so adding
a locale means adding its catalog files and editing nothing shared, and the seven
per-language catalog tasks never touch the same file.

Platforms that mandate a format also mandate how a locale is spelled:

| Locale    | PO and Fluent trees, Slint, Apple | VS Code | Android resource qualifier |
| --------- | --------------------------------- | ------- | -------------------------- |
| `zh-Hans` | `zh-Hans`                         | `zh-cn` | `b+zh+Hans`                |
| `ja`      | `ja`                              | `ja`    | `ja`                       |
| `de`      | `de`                              | `de`    | `de`                       |
| `es`      | `es`                              | `es`    | `es`                       |
| `fr`      | `fr`                              | `fr`    | `fr`                       |
| `pt-BR`   | `pt-BR`                           | `pt-br` | `b+pt+BR`                  |
| `bg`      | `bg`                              | `bg`    | `bg`                       |

VS Code ships no Bulgarian display language of its own; the extension's `bg` files take
effect when a language pack sets VS Code's display language to `bg`.

### Locale negotiation and fallback

Serves: L10N-AREQ1.

Each surface resolves one locale at start, and again when the user changes it:

1. **Configuration first.** The user's explicit choice: the `locale` configuration key
   (a BCP 47 tag, or `auto`, the default; environment `AH_LOCALE`) for the TUI, the
   Slint launcher and the Electron shell; the account preference for the WebUI (synced
   like the theme preference, `webui/app/src/lib/theme-account-sync.ts`), which a
   locale cookie carries to server-side rendering. The key's scope declaration
   ([Configuration.md § Key scopes](Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys))
   is part of L10N.T5. It is the language of Agent Harbor's own interface, not the
   language agents answer in (`agent-config.agents.<agent>.language`).
2. **Then the OS locale.** On Linux and other POSIX systems `LC_ALL`, then
   `LC_MESSAGES`, then `LANG`; on macOS and Windows the system's preferred languages
   (the `sys-locale` crate, already locked through Slint); in the browser
   `navigator.languages`; in Electron `app.getPreferredSystemLanguages()`; in VS Code
   the display language (VS Code negotiates; the extension does not). `C`, `POSIX` and
   their encoding variants (`C.UTF-8`) mean English. The encoding and modifier parts of
   a POSIX value (`de_DE.UTF-8@euro`) are dropped and `_` becomes `-` before matching.
3. **Matching.** The requested list is matched against the locales present with the
   filtering strategy of `fluent-langneg` (Rust) and `@fluent/langneg` (TypeScript),
   which apply likely subtags: `zh`, `zh-CN` and `zh-SG` resolve to `zh-Hans`; `zh-TW`
   and `zh-HK` (Traditional) match nothing; `pt` and `pt-PT` resolve to `pt-BR`; `de-AT`
   resolves to `de`. No match means `en`. Both libraries apply likely subtags only with
   likely-subtags data: in Rust `unic-langid` must be built with `likelysubtags`, which
   `ah-l10n` enables, and `@fluent/langneg` uses its own table. Without the data the
   filtering strategy's last step, a language-only range, matches `zh-TW` to `zh-Hans`,
   so each runtime's negotiation table test includes `zh-TW` and `zh-HK`.

A message missing in the resolved locale falls back to its `en` text, never to its ID.
Numbers, dates, relative times and lists are formatted for the resolved locale (Fluent's
`NUMBER` and `DATETIME` in Rust, MessageFormat 2's `:number` and `:datetime` in
TypeScript), never for an ambient default the user did not choose.

### Pseudo-locales

Serves: L10N-AREQ1, L10N-AREQ4, L10N-AREQ5.

Two pseudo-locales, named after Android's, find layout faults before any translation
exists:

- `en-XA` (expansion): every letter becomes an accented look-alike, and each text grows
  by about 40% (more for short texts), wrapped in `[` and `]`, so truncation, clipping
  and concatenated strings show.
- `ar-XB` (right to left): the locale's direction is right to left, and each text is
  wrapped in U+202E RIGHT-TO-LEFT OVERRIDE and U+202C POP DIRECTIONAL FORMATTING, so
  English reads mirrored and any physical-direction layout shows.

Neither has catalog files. Each is the source catalog with a text transform applied by
the runtime to literal text only: in TypeScript to the text parts of each MessageFormat 2
pattern, never to placeholders, markup, declarations or variant keys; in Rust to Fluent's
text elements (`set_transform` in `fluent-bundle`), which leaves placeables untouched. The
two implementations agree through shared test vectors in `l10n/pseudo-vectors.toml`,
written as plain text with placeholders so that one vector checks both formats.
Pseudo-locales are offered only in development builds and tests, never in a release's
language picker.

### Message format and message IDs

Serves: L10N-AREQ1, L10N-AREQ4.

- **TypeScript (WebUI, Electron): MessageFormat 2 in PO.** Messages are
  [Unicode MessageFormat 2](https://www.unicode.org/reports/tr35/tr35-messageFormat.html)
  patterns, formatted by the `messageformat` package (version 4, the MessageFormat 2
  implementation for JavaScript). They are stored in gettext PO files with this mapping,
  which IsoNim uses too:
  - a source-text message: `msgctxt` is its context (absent when it has none), `msgid`
    its source text; a context may not start with `id:` and may not be empty, since a key
    does not tell an empty context from none while PO does. A `tn` literal's `msgid` is the
    whole MessageFormat 2 message it compiles to (`.local $__n = {$count :number}`,
    `.match $__n`, its `one` and `*` variants), from which the tooling reads back the
    count name, singular and plural that its key hashes, after any leading
    `.input {$name :string}` lines, the form `vars` writes. A `t` literal without `id` whose
    text has exactly that shape, after any such lines, is refused, because the tooling would
    read it back under the `tn` key, and `tn` refuses texts or a count name that the tooling
    would not read back unchanged;
  - a typed ID, or a literal with `id`: `msgctxt` is `id:` followed by the ID, `msgid` its
    English source message;
  - `msgstr` is the translation, itself a MessageFormat 2 pattern;
  - plurals and selects are written inside the pattern with `.match`, never with PO's
    `msgid_plural` and `Plural-Forms`, which carry gettext's C plural expressions instead
    of CLDR's rules; the header names `Language`, `Content-Type: text/plain;
charset=UTF-8` and `X-L10N-Format: messageformat-2`, and has no `Plural-Forms`;
  - translator comments are `#.`, source locations `#:`, and an unconfirmed translation
    carries PO's own `#, fuzzy` flag, with the previous source as `#| msgid`.
- **Rust (TUI, the launcher's Rust side): Fluent, for now.** The Rust crates keep
  [Fluent](https://projectfluent.org/fluent/guide/) `.ftl` until a MessageFormat 2 crate
  exists (L10N-AREQ4). A message there is written in Fluent's syntax, and an unconfirmed
  translation carries the comment `# fuzzy: was <key>` above it. When Rust moves to
  MessageFormat 2, its catalogs convert to PO; plain literals keep their keys, since
  `{$name}` reads the same in both, and `tn!` keys do not depend on the syntax
  (§ Message API, Keys). A `t!` literal with `vars` changes its key, since its MessageFormat 2
  form hashes the declarations that the Rust form leaves out of its text.
- **Platform formats** where the platform mandates one: VS Code NLS for the extension,
  `.po` for Slint's `@tr()` (Slint's own gettext use, not MessageFormat 2), `.xcstrings`
  for the macOS app, `strings.xml` for Android.
- **Typed IDs** are kebab-case and begin with their namespace
  (`task-details-save-status-saved` in namespace `task-details`), so parallel extraction
  tasks cannot collide. An ID never changes meaning: changing what an English message
  says, beyond fixing its wording, gives it a new ID. A wording fix keeps the ID, and PO's
  merge marks each translation fuzzy until a translator confirms it. **Literal messages**
  are keyed by their text and context instead
  ([Message API](#message-api-source-text-and-typed-ids)), so a rewording gives them a new
  key by construction.
- **Placeholders** are named variables (`{$count}`), never positional. Plurals and
  grammatical variants use selectors over CLDR plural categories (`.match` in
  MessageFormat 2, select expressions in Fluent). Sentences are never concatenated from
  fragments.
- **Accessible names and tooltips** of an element are separate messages with dotted IDs
  (`task-details-save.aria-label`, `task-details-save.title`), since MessageFormat 2 has
  no attributes; the generated `msg` groups them under the element
  (`msg.taskDetails.save.ariaLabel()`). The Rust side keeps Fluent attributes.
- **Comments** for translators precede every message that has a placeholder, a selector
  or a word with more than one reading.
- **Bidi isolation** is on for right-to-left locales only, so English output stays
  byte-identical to today's and existing golden tests hold.

### Message API: source text and typed IDs

Serves: L10N-AREQ2, L10N-AREQ4.

Both runtimes offer the two forms of L10N-AREQ2 over one message value. The model is
the IsoNim message API, so a developer who writes
Nim, Rust and TypeScript in this workspace meets one design three times.

|                            | Rust (`ah-l10n`)                                                                     | TypeScript (WebUI module)                                                             |
| -------------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------- |
| Source text                | `t!("Save draft")`, `t!("{$user} replied", user = name)`, `t!("Open", ctx = "verb")` | `` t`Save draft` ``, `` t`${user} replied` ``, `` t({ ctx: "verb" })`Open` ``         |
| Plural helper              | `tn!("{$count} file", "{$count} files", count = n)`                                  | `tn("{$count} file", "{$count} files", { count })`                                    |
| Gender and other selection | `t!("{$user} is online", user = name, vars(gender = g))`                             | `t({ vars: { gender } })` with `.input {$gender :string}` and `.match` in the pattern |
| Typed ID                   | `msg::task_details::save_status_saved()`, `msg::tui::hunks_selected(count)`          | `msg.taskDetails.saveStatusSaved()`, `msg.tui.hunksSelected({ count })`               |
| Message value              | `Msg` (a key plus bound arguments), not `String`, not `&str`                         | `Msg` (a branded object), not `string`                                                |
| Rendered by                | `localizer.format(&msg)`; widgets take `Msg`                                         | `format(msg)`, `<T msg={…} />`; components take `Msg`                                 |
| Verbatim text              | `Msg::verbatim(s)`                                                                   | `verbatim(s)`                                                                         |

- **One message value.** Both forms produce `Msg`; nothing downstream knows which form
  named a message. Component and widget parameters that show text take `Msg`, so passing
  a `&str` or `string` there is a type error rather than a missed extraction. In Rust
  `Msg` implements neither `From<&str>` nor `Display`; in TypeScript it is a branded type
  no string literal satisfies.
- **The source-text form takes only a literal.** `t!` is a procedural macro and accepts a
  string literal only; the TypeScript `t` tag is rewritten at build time by a Vite (and
  Vitest) plugin and the build fails on a tag whose strings are not static. Every bundle
  of WebUI code runs that plugin and resolves `@agent-harbor/webui-shared` to its sources
  as the app does, the service worker's notes bundle included: a tag the plugin did not
  rewrite throws at run time. Options:
  `ctx` (gettext's `msgctxt`; it may not be empty, since a key does not tell an empty
  context from none), `comment` (a translator note), `id` (an explicit key for a
  message whose wording will change), `vars` (arguments the source does not render but a
  translation may select on).
- **Arguments.** Placeholders are `{$name}`, bound by named arguments. A placeholder with
  no named argument binds a local variable of the same name, in Rust (the macro expands
  to that identifier, so an unbound name is an ordinary compile error) and in TypeScript,
  where `${name}` in the template binds `name`. Any interpolation other than a bare
  identifier is a build error, because translators would see it. In TypeScript a number
  argument reaches a bare placeholder as its plain `String()` form, so English output
  stays what the template literal printed ("5234 ms", not "5,234 ms"); a message that
  wants the locale's number formatting says so (`{$x :number}`). `tn` selects its plural
  on a local `:number` copy of the count and shows the count plain.
- **Gender and other selection** in the source-text form. A translation can only select
  on an argument the source declares, so the source declares it:
  - in TypeScript the pattern is MessageFormat 2 and may declare it itself
    (`.input {$gender :string}`, the text then quoted as a `{{…}}` pattern, since a
    MessageFormat 2 message with declarations needs a quoted body), and `vars` is
    shorthand that prefixes those declarations, sorted by name, and quotes the text as a
    `{{…}}` pattern;
  - in Rust, `vars(gender = g)` passes `gender` as a declared argument the English text
    does not render, and a Fluent translation selects on it (`{ $gender -> … }`), as
    IsoNim's declared variables do.
- **Plurals.** `tn` and `tn!` are for a source-text message whose only variation is
  plural; a message with more than one selector is a typed ID instead, while one written
  at several call sites stays one literal (§ Which form where, ruling D-L10N-REUSE). In
  TypeScript `tn`'s `vars` declarations go before the message it generates, sorted by
  name, and stay out of its key, as in IsoNim. Two `tn` literals without `id` that differ
  only in the variable names `vars` declares would have one key and two source messages,
  so they are refused, the error naming both sites and suggesting a `ctx` for one of them.
  In Rust the extractor refuses two `t!` or two `tn!` calls without `id` that differ
  only in those names, since one catalog entry cannot declare both sets; the error names
  both places (project-management ruling, 2026-12-25). Two `tn`, two `tn!` or two `t!`
  literals with the same `id` that declare different variable names are refused as well,
  since one ID has one source message; the [catalog checker](#catalog-checker) reports
  both places. `vars` may name neither the count nor `__n`, the local that TypeScript's
  generated message selects on: `tn` and `tn!` both refuse such a name at compile time,
  with an error that names the variable.
- **Keys.** A message's key is 64 bits, the same derivation in Nim, Rust and TypeScript:
  - the first eight bytes of SHA-256, read as a big-endian unsigned integer, over the
    UTF-8 bytes of `"l10n-msg-1" 0x00 domain 0x00 …`;
  - a literal: domain `lit`, then `ctx 0x00 text` (an absent context is the empty
    string); a typed ID, or a literal with `id`: domain `id`, then the ID; a plural
    helper: domain `tn`, then `ctx 0x00 count-argument-name 0x00 singular 0x00 plural`,
    so its key depends neither on the message syntax it generates nor on `vars`;
  - `text` is NFC with each CR LF turned into LF, and nothing else is normalized;
    TypeScript writes each `${name}` of a template as `{$name}` before hashing, so
    `` t`${user} replied` `` and `t!("{$user} replied", …)` share a key; in TypeScript a
    `t` literal with declarations, its own or from `vars`, is hashed in its complete form, the
    declarations followed by the quoted `{{…}}` pattern, while in Rust `vars` is not part
    of the text, so a `t` literal with `vars` has different keys in the two;
  - spelled in catalogs as `t-` followed by the key as an unsigned integer in base 32,
    most significant digit first, left-padded with `0` to 13 digits, in the lower-case
    Crockford alphabet `0123456789abcdefghjkmnpqrstvwxyz`.

  The shared reference vectors (D-L10N-TN-KEY) include:

  | Message                                                                        | Key (hex)          | Catalog spelling  |
  | ------------------------------------------------------------------------------ | ------------------ | ----------------- |
  | literal: context `verb`, text `Open`                                           | `337d6bfa47f81665` | `t-36zbbz93zg5k5` |
  | typed ID `topic-replies`                                                       | `200b22adb2ed778a` | `t-202s2npsetxwa` |
  | `tn`: no context, count argument `count`, `{$count} reply`, `{$count} replies` | `46d3bd24bec03733` | `t-4dmxx4jzc0dsk` |

  The vectors are `l10n/key-vectors.toml`, written by the reference script
  `l10n/tools/l10n_vectors.py`, which uses only Python's `hashlib` and `unicodedata`.
  Every product that derives keys keeps a byte-identical copy written by the same script
  (IsoNim's is `tests/i18n/fixtures/key-vectors.toml`), and each runtime tests against it,
  so no implementation writes the vectors it is checked against.

- **Typed IDs** are generated from the English catalogs at build time: `ah-l10n`'s
  `build.rs` helper generates a `msg` module per namespace from the Fluent catalog (one
  function per message, one typed parameter per variable), as `i18n-embed-fl`'s `fl!`
  checks IDs and arguments against the fallback catalog; the Vite plugin generates `msg`
  with TypeScript signatures from the English PO entries whose context starts with `id:`.
  A missing ID or argument is a compile error.
- **What each compiler checks.** In both languages: the literal parses, every
  placeholder is bound, no unknown argument is passed, typed IDs exist and take their
  declared arguments. **Collisions are checked by the extractor and the catalog
  checker**, not by `t!`: a Rust procedural macro runs once per call site without a
  program-wide view, so it cannot see a colliding literal in another crate. The Vite
  plugin sees the whole bundle and fails the build on a collision as well. IsoNim and
  GRIP make a collision a compile error, which Rust cannot.
- **Namespaces of literals.** A TypeScript literal belongs to its file's namespace
  (§ Namespaces). A Rust literal belongs to its crate's namespace: `ah-tui` is `tui`,
  `ah-background` is `launcher`, and any other crate that adopts `ah-l10n` declares its
  namespace in its `Cargo.toml` (`[package.metadata.ah-l10n] namespace = "…"`), which the
  extractor reads.
- **Extraction.** `just l10n-extract` runs the Vite plugin's extraction over the WebUI
  and Electron sources and a `syn`-based scanner over the Rust crates. For TypeScript it
  writes each namespace's template `<tree>/templates/<namespace>.pot` (literals and the
  English typed IDs) and merges every locale's `<tree>/<locale>/<namespace>.po` against
  it with PO's merge: a reworded literal's translation moves to its new key marked
  `#, fuzzy` with its previous source, as gettext's `msgmerge` does. For Rust it writes
  `<crate>/l10n/en/<namespace>.literals.ftl` and carries reworded translations with the
  `# fuzzy: was <key>` comment. A fuzzy entry is never shown (§ Catalog checker).
  The Rust scanner finds `t!`/`tn!` calls inside other macros' arguments too
  (`format!`, `vec!`, at any depth, and inside another call's arguments), whose tokens
  `syn` does not parse. A call it cannot reach (one inside an attribute such as
  `cfg_attr`) is an extraction error, and so is a literal call written inside a
  `macro_rules!` body, whose expansions extraction does not see; a templated call there
  (with `$` fragments) is not a message and is skipped. A message built at run time
  rather than written as a `t!`/`tn!` literal is outside extraction altogether.
  `just l10n-xliff-export` and `l10n-xliff-import` exchange every catalog, PO and Fluent,
  as XLIFF 2 for translation tools.
- **Which form where.** Extraction tasks wrap an existing English literal in `t!` or
  `` t`…` `` when it is a whole sentence or label, including one whose only variation is
  a plural (`tn`) or a declared gender (`vars`). The same literal written at several call
  sites is one message: its key is its text and context, so it is translated once. A
  typed ID in the namespace's English catalog is for a message whose meaning must stay
  the same across components whatever its English wording, for long or structured text
  (a message with more than one selector, for example), and for key letters, as in the
  TUI. Where the
  same English text means different things, each meaning gets its own context, not an
  ID. Both forms are reviewed the same way. _Ruling D-L10N-REUSE._

### Catalog providers selected at build time

Serves: L10N-AREQ3, L10N-AREQ4.

The application calls the message API; which providers resolve it is build
configuration, in the manner of nim-chronicles' `-d:chronicles_sinks`. The provider names
are the ones IsoNim and GRIP use:

| Provider    | Holds                                                                             | Rust                                     | TypeScript                                                          |
| ----------- | --------------------------------------------------------------------------------- | ---------------------------------------- | ------------------------------------------------------------------- |
| `static`    | Catalogs compiled into the binary or bundle, checked at build time                | Cargo feature `ah-l10n/static` (default) | Vite plugin option `providers: ['static']` (default)                |
| `files`     | Catalog files read from the directory `l10n.dir` names, at start, checked at load | feature `ah-l10n/files`                  | —                                                                   |
| `overrides` | Entries set at run time, checked at load                                          | feature `ah-l10n/overrides`              | `providers: ['overrides', …]`                                       |
| `assets`    | One asset per locale and namespace, fetched on a locale switch                    | —                                        | `providers: ['assets']` (the `import.meta.glob` loading of § WebUI) |
| `source`    | Nothing but the English text every build carries                                  | build without `static`                   | `providers: ['source']`                                             |

- **Order.** For a message, the runtime walks the locale's fallback chain and, for each
  locale, asks the providers in their order; the first that has the message wins, then
  the English text, which every build carries. In TypeScript the order is the plugin
  option's. In Rust it is fixed, `overrides`, `files`, `static`, because Cargo features
  are an unordered set: a feature only enables its layer.
- **Checked at load.** `files` and `overrides` check each entry against the compiled
  English message of its key. An entry for an unknown key, one that uses a variable the
  message does not declare, uses a text argument as a number, or does not parse, is
  refused with its reason, which the runtime reports; the previous text stays.
- **`l10n.dir`** is a configuration key of scope `invocation`
  ([Configuration.md § Key scopes](Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys))
  that admits only the built-in default (unset), system, managed and user files: never
  the workspace file, a repository file or the repo-user file, so a repository cannot
  supply the text Agent Harbor's interface shows. It is read when the TUI or the launcher
  starts; a changed value takes effect at the next start. Its declaration is part of
  L10N.T5.
- **Application code never names a provider.** A surface changes provider by changing
  its Cargo features or Vite configuration; no call site changes.
- **Unselected providers are not linked.** A Rust build without `files` contains no file
  loader; a WebUI build without `assets` compiles every locale in.
- The defaults: the TUI and the Slint launcher's Rust side select `static`; the WebUI
  and Electron select `assets` for locales other than English (today's design in
  § WebUI).

### Catalog layout

Serves: L10N-AREQ1, L10N-AREQ4. Assumes: D-L10N-6 A.

Each TypeScript namespace has a template and one PO file per locale; each Rust namespace
has Fluent files per locale. A translation management system reads each with one file
mask per namespace (`webui/l10n/*/task-details.po` against
`webui/l10n/templates/task-details.pot`) whenever one is adopted.

| Tree or files                                                                        | Format                | Owner surface                                    |
| ------------------------------------------------------------------------------------ | --------------------- | ------------------------------------------------ |
| `webui/l10n/templates/<namespace>.pot`, `webui/l10n/<locale>/<namespace>.po`         | PO, MessageFormat 2   | WebUI (all three workspaces)                     |
| `electron-app/l10n/templates/electron.pot`, `electron-app/l10n/<locale>/electron.po` | PO, MessageFormat 2   | Electron shell                                   |
| `crates/ah-tui/l10n/<locale>/tui.ftl`, `tui.literals.ftl`                            | Fluent                | TUI                                              |
| `crates/ah-background/l10n/<locale>/launcher.ftl`, `launcher.literals.ftl`           | Fluent                | Slint launcher's Rust side (tray, notifications) |
| `crates/ah-background/ui/translations/<locale>/LC_MESSAGES/ah-background.po`         | gettext `.po` (Slint) | Slint launcher's `.slint` files                  |
| `ide-plugins/vscode/package.nls.<vscode-locale>.json`                                | VS Code NLS           | extension manifest contributions                 |
| `ide-plugins/vscode/l10n/bundle.l10n.<vscode-locale>.json`                           | VS Code `l10n`        | extension code and webviews                      |
| `apps/macos/AgentHarbor/.../Localizable.xcstrings`                                   | String Catalog        | macOS app                                        |
| `apps/android-terminal/app/src/main/res/values-<qualifier>/strings.xml`              | Android resources     | Android terminal                                 |

Each PO and Fluent tree also holds `<tree>/<locale>/_locale.toml`, the locale's
[review status](#translation-status-and-review). The English typed IDs are written by
the extraction tasks (`<tree>/en/<namespace>.po` entries with an `id:` context, or the
Rust `en/<namespace>.ftl`); the templates and the Rust `*.literals.ftl` files are written
only by `just l10n-extract`; every other locale's files are written by that locale's
catalog task. Repository-wide data lives in `l10n/`: `locales.toml`, `glossary.toml`,
`terms/<locale>.toml`, `pseudo-vectors.toml` and `key-vectors.toml`.

### Namespaces

Serves: L10N-AREQ1.

Each WebUI source directory belongs to exactly one namespace, and code may use only the
messages of its own namespace. Duplicated short texts ("Cancel") across namespaces are
accepted: translation memory absorbs them, and no namespace depends on another's
catalog. The machine-readable map is `webui/l10n/namespaces.json`, written whole by
L10N.T6 before any extraction starts, so no extraction task edits it. The literal-string
lint rule and the catalog checker read it.

Paths are relative to `webui/app/src` unless they start with `webui/`; each was checked
to exist at `9f250772a`.

| Namespace      | Area | Directories                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| -------------- | ---- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `task-details` | a    | `components/task-details`, `pages/task-details`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `task-feed`    | b    | `components/task-feed`, `components/changes-sidebar`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `app-shell`    | c    | `components/layout`, `components/common`, `pages/home`, `routes/(app)`, `routes/(app).tsx`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `portal`       | d    | `components/portal`, `pages/portal`, `routes/portal`, `routes/portal.tsx`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `admin`        | e    | `components/admin`, `pages/admin`, `routes/admin`, `routes/admin.tsx`, `pages/auth`, `routes/auth`, `pages/sign-in`, `pages/sign-out`, `webui/admin/src`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `calls`        | f    | `components/calls`, `components/call`, `pages/call-demo`, `components/llm-traffic`, `pages/llm-traffic`, `components/platform`, `lib/voice`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `shared`       | g    | `webui/shared/src`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `app`          | h    | everything else under `webui/app/src` that holds UI text: `components/` activity-feed, browse-page, dashboard, data-access, fleet-pulse, inbox, markdown, marketplace, onboarding, org-chart, plugins, settings, sidebar, telemetry, ui; `pages/` account-limits, analytics, arena, changes, credentials, dashboard, data-source-audit, inbox, leaderboard, marketplace, notes, onboarding, org-chart, plan, scheduled-tasks, session-analytics, settings, shared-session, welcome, workspace-index; `routes/labs`, `routes/settings`, `routes/welcome.tsx`, `routes/onboarding.tsx`, `routes/[...404].tsx`; `contexts/`, `services/`, `stand-ins/`, `hooks/`, `state/`, `lib/` other than `lib/voice`, and the root `.tsx` files |

Not in any namespace, because they hold no product text: `__tests__/`, `test/`,
`stories/`, `architecture/`, `assets/`, `styles/`, and the runtime itself,
`webui/shared/src/l10n/`. Story files render messages from the namespace of the
component they show.

A view-model in `viewmodel/` belongs to the namespace of the area that renders it, mapped
file by file in `webui/l10n/namespaces.json`; one rendered by several areas belongs to
the one area other than `app` that renders it, else to `app`. View-models build their
text outside JSX, where the literal count cannot see it, so an extraction task's review
reads them. _Source: project-management ruling D-L10N-VIEWMODEL, 2026-12-12, under
the operator's delegation; `configure-credentials-vm` is rendered only by
`components/portal`, so it is `portal`'s by the same rule._

### Runtimes by surface

#### WebUI

Serves: L10N-AREQ1, L10N-AREQ4. Assumes: D-L10N-3 A for the picker's label.

- **Module.** `webui/shared/src/l10n/`, exported as `@agent-harbor/webui-shared/l10n`, so
  `webui/app`, `webui/admin` and the Electron renderer share one runtime. It wraps
  the `messageformat` package (MessageFormat 2) and `@fluent/langneg`, which negotiates
  locales and does not depend on the Fluent format. A reactive locale signal drives the message
  API of [Message API](#message-api-source-text-and-typed-ids) (the `` t`…` `` tag, `tn`,
  the generated `msg` typed IDs, `format` and the `<T>` component); changing the locale
  re-renders without a reload. A Vite plugin, shared with Vitest and the Electron
  renderer's build, rewrites tags into keys, generates `msg` and selects the
  [providers](#catalog-providers-selected-at-build-time).
- **Loading.** English messages are compiled in. Other locales are loaded per namespace
  on demand (the `assets` provider), discovered at build time from `webui/l10n/*/*.po`
  with Vite's `import.meta.glob`, so a new locale directory needs no code change. The
  plugin compiles each PO file to a module of pre-parsed MessageFormat 2 messages, with
  fuzzy entries left out, so the browser parses no PO.
- **Server rendering.** SolidStart renders with the locale from the locale cookie, else
  from `Accept-Language`, sets `<html lang dir>`, and passes the locale to the client so
  hydration matches.
- **Language picker.** In the settings page: the discovered locales, each named in its
  own language (`Intl.DisplayNames`), a locale under machine review labelled "beta" with
  a link to the product's feedback entry point.
- **Server text.** The WebUI does not translate text the server or an agent produced.
  For REST errors it renders its own message for the error code and keeps the server's
  English `detail` as secondary text.

#### Electron shell

Serves: L10N-AREQ1, L10N-AREQ4.

The main process (menus, tray, dialogs, notifications, the loading page) and the
renderer's onboarding wizard and health page use the WebUI module above with
`electron-app/l10n/` (namespace `electron`). The shell resolves the locale from the
`locale` key, then `app.getPreferredSystemLanguages()`, rebuilds its menus when it
changes, and starts Chromium with `--lang=<locale>` so the WebUI windows it hosts see the
same first preference.

#### VS Code extension

Serves: L10N-AREQ1.

VS Code mandates the format, so D-L10N-4 does not apply. Manifest contributions
(commands, views, settings descriptions) use `%key%` placeholders in `package.json`
with `package.nls.json` and `package.nls.<vscode-locale>.json`. Code uses
`vscode.l10n.t()`, with `bundle.l10n.json` generated by `@vscode/l10n-dev` and the
translations in `l10n/bundle.l10n.<vscode-locale>.json`; the manifest's `l10n` field
points at `./l10n`. Webviews receive the bundle from the extension host and use
`@vscode/l10n`. `vscode.l10n` has existed since VS Code 1.73, so localization sets no
higher engine floor than the extension already declares.

#### ah-l10n (Rust)

Serves: L10N-AREQ1, L10N-AREQ4. Assumes: D-L10N-2 A for its consumers.

`crates/ah-l10n` depends on no workspace crate other than its companion procedural-macro
crate `crates/ah-l10n-macros`, which depends on none. `ah-l10n` uses `fluent-bundle`,
`fluent-syntax` (to split and check catalogs), `fluent-langneg`, `unic-langid` (with
`likelysubtags`) and `sys-locale`, and `sha2` and `unicode-normalization` (0.1.25, for
the NFC of § Message API, Keys) for the key derivation; its `build` feature (the
`build.rs` helper and the extractor) adds `syn`, `proc-macro2` and `toml`.
`ah-l10n-macros` uses `syn`, `quote`, `proc-macro2`, `sha2`, `unicode-normalization`,
`fluent-syntax` and `toml`. All are at versions `Cargo.lock` already held, so both crates
build in a cloud container. Rust stays on Fluent until a MessageFormat 2 crate
exists (L10N-AREQ4); the switch replaces the Fluent dependencies and converts the
catalogs to PO, and changes no call site. It provides:

- negotiation as in [Locale negotiation and fallback](#locale-negotiation-and-fallback),
  from an explicit value and an injected view of the environment, so tests never read
  the host's locale;
- a localizer holding the resolved locale's bundle per namespace with `en` fallback,
  over catalogs a consumer embeds at compile time from its own `l10n/` tree, through the
  [providers](#catalog-providers-selected-at-build-time) its Cargo features select;
- the message API of [Message API](#message-api-source-text-and-typed-ids): `Msg`, the
  `t!` and `tn!` macros from `ah-l10n-macros`, and the `build.rs` helper that generates a
  consumer's `msg` module from its `en` catalogs;
- the pseudo-locale transforms and the locale's direction (`unic-langid`'s character
  direction).

Consumers: the TUI and the Slint launcher. The CLI is not one under D-L10N-2 A.

##### Design of ah-l10n

Serves: L10N-AREQ2, L10N-AREQ3, L10N-AREQ4.

- **Crates.** `crates/ah-l10n` (runtime, `build.rs` helper and extractor behind the
  `build` feature, binary `ah-l10n-extract`) and `crates/ah-l10n-macros` (`t!`, `tn!`).
  The key derivation, the literal grammar, the macro-argument parser and the namespace
  rule live once, in `ah-l10n/src/shared/`, and the macro crate compiles them through
  `#[path]`, so a macro and the extractor cannot derive different keys or read a call
  differently. `crates/ah-l10n-tests` is a fixture consumer (namespace `fixture`) with
  its own tree and `build.rs`.
- **Literal grammar.** A literal is text with two placeables: `{$name}` (a name is an
  ASCII letter, then letters, digits and `_`, so an unbound one captures the local of
  the same name) and the Fluent string literal `{"…"}`, which writes a brace. Any other
  `{` or `}` is a compile error. `ctx`, `comment`, `id` and `vars` are option names and
  cannot be placeholder names. The English Fluent entry a literal compiles to escapes
  what Fluent would otherwise trim or read as syntax (edge blanks, `[`, `*` and `.` at
  a line start, empty lines), so it renders exactly the literal.
- **`Msg`.** A message carries its namespace, catalog ID, key, bound arguments and its
  English Fluent source (a literal's entry, or the namespace's English file for a typed
  ID), so a build without `static` renders English from the message itself. Arguments
  convert through `ToArg` (text and numbers) and `ToNumArg` (numbers only): a `tn!`
  count and a typed-ID variable used as a number take `ToNumArg`, so text there is a
  compile error. A typed ID's attribute is its own function, `<message>_<attribute>`,
  keyed as `<id>.<attribute>`.
- **Load-time and build-time checks.** A Fluent file is split into entries by its line
  structure (Fluent's parser reports no spans) and each entry is checked on its own;
  accepted entries are joined back. The `static` provider runs the same checks in
  `build.rs`: a refused entry fails the build, a fuzzy one is left out silently.
  `files` and `overrides` report refusals (`Localizer::refusals`) and keep the previous
  layer's text. A literal's declared `vars` reach the checks through its English
  entry's `# vars:` comment.
- **Extraction output.** Each `<crate>/l10n/en/<namespace>.literals.ftl` entry carries
  `# ctx:`, `# id:`, `# comment:`, `# count:` (a `tn!`'s count argument), `# vars:` and
  one `# at: <path>:<line>` per use, above the entry. A reworded literal is recognized by
  a new key at one of the old key's `# at:` locations; each locale's translation moves to
  the new key under `# fuzzy: was <old key>`. A translation whose key is gone with no
  successor is kept as `# obsolete:` comment lines. Two literals with one key and
  different texts fail extraction.
- **Pseudo-locales.** `en-XA` replaces each ASCII letter with its look-alike and grows
  a message with n characters of text (placeholder values not counted) by
  `ceil(2n/5) + 2` characters (none when n = 0), taken from the repeating filler
  `one two three … ten` (each word followed by a space) and right-trimmed, after one
  space, inside `[` and `]`.
  `ar-XB` wraps each non-empty text run in U+202E … U+202C and isolates placeholders
  (U+2068 … U+2069) except in a message that is one placeholder alone, as Fluent does.
  Both use English plural rules. `l10n/pseudo-vectors.toml` holds the table, the filler
  and the vectors; `l10n/tools/l10n_vectors.py` writes it and `l10n/key-vectors.toml`,
  and `--check` reports a stale file.
- **The build matrix.** `crates/ah-l10n-tests/tests/build_matrix.rs` builds a fixture
  crate outside the workspace, offline against the workspace's `Cargo.lock`: the
  compile-fail cases, each with a passing twin; a build without `static` (English); and
  a build with and without `files`, searching the binary for the loader's unmangled
  symbol `ah_l10n_files_provider_load`.

#### TUI

Serves: L10N-AREQ1, L10N-AREQ4.

The TUI's text moves to `crates/ah-tui/l10n/<locale>/tui.ftl` and `tui.literals.ftl`
(namespace `tui`) through `ah-l10n`. The unused stub `KeyboardLocalization` in
`crates/ah-tui/src/settings.rs` (a `unic_langid::LanguageIdentifier` holder whose
methods return English and whose comments name Fluent) is replaced by it, and
keyboard-operation descriptions become `tui` messages. The spinner's `Alt` text ([TUI-Color-Theme.md](TUI-Color-Theme.md)) is a
`tui` message. Widths are measured in terminal cells, so double-width CJK text lays out
correctly. Under a right-to-left locale the TUI mirrors its panel order and alignment;
shaping text inside a cell is left to the terminal.

- **One localizer per process.** `ah_tui::l10n` resolves the interface language once
  per `ah` process: `main.rs` calls `init` for every command after loading the
  configuration (`locale` and `l10n.dir`; refusals are logged), so the dashboard, the
  recorder's palette and an attach all follow the configured locale. It falls back to the
  environment when nothing called `init` (a test, or a binary that loads no
  configuration). Views format a
  `Msg` with `l10n::tr` where ratatui needs text. A test renders another locale with
  `with_localizer`, which overrides the localizer on its own thread only.
- **Keyboard operations.** Each `KeyboardOperation` has a `tui-keyboard-<operation>`
  typed ID; `description()` returns it. `english_description()` formats it with an
  English localizer for the surfaces that stay English (the CLIs under D-L10N-2 A), so
  the English catalog is the only copy of the text.

#### Slint launcher

Serves: L10N-AREQ1, L10N-AREQ4 (Slint's own `.po` is platform-mandated).

Strings in `crates/ah-background/ui/*.slint` use `@tr()`, with gettext catalogs bundled
at build time; the launcher selects the bundled translation for the locale `ah-l10n`
resolved. Text the launcher's Rust side produces (tray menu, notifications) uses
`crates/ah-background/l10n/` (namespace `launcher`). Where a Slint layout does not
mirror by itself, the `.slint` files read a direction property the Rust side sets.

- **Catalogs.** Slint bundles `<dir>/<locale>/LC_MESSAGES/<crate>.po`
  (`slint_build::CompilerConfiguration::with_bundled_translations`), so the launcher's
  catalogs are named after its crate, `ah-background.po`. A `@tr()` call's context is
  its `"ctx" =>`, else the name of its enclosing component or global, as the Slint
  compiler assigns it; each catalog entry's `msgctxt` is that context. Text is never
  built by concatenation: `@tr("Remove {}", name)`, so a translation can move the value.
- **Pseudo-locales.** Slint has no transform hook, so `build.rs` writes `en-XA` and
  `ar-XB` catalogs beside the real ones from the `.slint` files' `@tr()` calls
  (`ah_l10n::slint_tr::bundle`), with the transforms of L10N-AREQ5 applied to the text
  and Slint's `{}`, `{0}` and `{n}` placeholders left as they are.
- **Selection.** When the launcher window is created, `ah_background::l10n` (the
  process localizer of `ah_l10n::process_localizer!`) resolves the locale, the window
  selects the bundled catalog of that name (`slint::select_bundled_translation`), and a
  locale with no catalog shows the source text. The exported global `Locale` carries
  `right-to-left`, set from the resolved locale's direction.
- **Configuration.** The launcher reads no configuration files today, so its locale
  comes from `AH_LOCALE` (the `locale` key's environment form) and the OS locale;
  reading the `locale` key itself waits until the launcher loads configuration.

#### macOS app and Android terminal

Serves: L10N-AREQ1.

Platform formats, platform negotiation. The macOS app (`apps/macos/AgentHarbor`) uses a
String Catalog (`Localizable.xcstrings`) and SwiftUI's leading and trailing edges. The
Android terminal (`apps/android-terminal`) uses `res/values-<qualifier>/strings.xml`,
`android:supportsRtl="true"`, start and end attributes, and Android's own `en-XA` and
`ar-XB` pseudo-locales in debug builds. The terminal's emulated screen content is never
translated or mirrored.

#### Docs site and agent-harbor.com

Serves: L10N-AREQ1. Assumes: D-L10N-2 B or C for the docs site; later otherwise. agent-harbor.com waits for a later marketing-copy decision.

Both sites are static exports (`output: 'export'`), which rules out the request-time
middleware Next's and Nextra 4's locale routing rely on. Locales are therefore path
segments generated at build time: English keeps today's unprefixed URLs, so no existing
link breaks, and each other locale is served under `/<locale>/`, with its pages built
from per-locale content and the static parameters of each locale. Navigation, search and
version links stay within the locale; Pagefind builds one index per page language from
`<html lang>`. A page not yet translated links to its English original instead of
falling back silently. Legal and privacy pages are never machine-translated (D-L10N-3
A). agent-harbor.com follows the same scheme once a later decision puts its marketing
copy in scope; D-L10N-2 does not, under any of its options, so L10N.T9 stays blocked.

### Right-to-left layouts

Serves: L10N-AREQ1.

- **Direction from the locale.** `<html dir>` (and the equivalent in each runtime)
  follows the resolved locale's direction.
- **Logical utilities.** Layout uses Tailwind 4's logical utilities: `ms-`/`me-` for
  `ml-`/`mr-`, `ps-`/`pe-` for `pl-`/`pr-`, `start-`/`end-` for `left-`/`right-`,
  `text-start`/`text-end` for `text-left`/`text-right`, `border-s`/`border-e`,
  `rounded-s`/`rounded-e`, `float-start`/`float-end`. At `9f250772a` the production
  sources of `webui/app/src` and `webui/shared/src` (tests and stories excluded) hold
  591 of the physical utilities `ml-*`, `mr-*`, `pl-*`, `pr-*`, `left-*`, `right-*`,
  `text-left` and `text-right`, in 136 files, and none of their logical counterparts.
  Each extraction task replaces them in the files it touches.
- **Directional icons** (arrows, chevrons, "back", progress) mirror with `rtl:` variants;
  icons that are not directional (logos, play, clocks, check marks) do not.
- **Always left to right:** code, terminal panes, diffs, file paths, commands, logs,
  identifiers and URLs, each wrapped in an element with `dir="ltr"`. User and agent text
  (task titles, messages) uses `dir="auto"`, so its own script decides.

### Glossary and term base

Serves: L10N-AREQ1. Assumes: D-L10N-5 A (the list moves to the policy).

`l10n/glossary.toml` lists what is never translated. The catalog checker verifies that a
glossary term in an `en` message appears unchanged in every translation:

- product and component names: Agent Harbor, AgentHarborFS, `ah`;
- other products and tools: Claude Code, Codex, Goose, Grok, MiniMax Code, Muse,
  OpenCode, ZCode, VS Code, Electron, Git, GitHub, Nix, Reprobuild, `repro`, tmux;
- protocol names: MCP, ACP;
- everything written in code font: commands, flags, configuration keys, environment
  variables, file paths, error codes.

`l10n/terms/<locale>.toml` is each locale's term base: how Agent Harbor's own terms
(task, session, workspace, branch, snapshot, fleet, hub, inbox) are translated, written
by that locale's catalog task and kept consistent by its reviewer.

### Never-localized outputs

Serves: L10N-AREQ1. Assumes: D-L10N-2 A (CLI output); D-L10N-5 A (the list moves to the
policy).

These stay English and byte-identical whatever the locale:

- `--json` and every other machine-readable output: REST bodies and OpenAPI, SSE and
  NDJSON streams, exit codes, error codes and problem types;
- logs, traces, session recordings and telemetry;
- configuration keys and values, environment variables, command and flag names;
- text Agent Harbor sends to agents (prompts, injected blocks, harness messages). This
  is a design choice the owner has not confirmed and no D-L10N decision covers; it stays
  an open item in [Prompt-Engineering.md § Open Items](Prompt-Engineering.md#open-items);
- `repro` output;
- the CLIs' human-readable output and `--help` (until D-L10N-2 C).

### Translation status and review

Serves: L10N-AREQ1. Assumes: D-L10N-3 A, D-L10N-6 A.

Each locale's `_locale.toml` records `review = "machine"` or `review = "native"`, and its
reviewers. Catalogs are written by AI translation, ship with `review = "machine"`, and
the WebUI and Electron pickers label such a locale "beta". A native reviewer reviews a
locale in a pull request against its catalog files and term base, then sets
`review = "native"`; `bg` has a reviewer now. A change that adds or changes an `en`
message adds its translation to every locale file of that namespace in the same change;
a translation marked fuzzy does not count as present, and its translator confirms or
rewrites it in that change.
Legal and privacy texts are never machine-translated: they stay English until a human
translation exists.

### Catalog checker

Serves: L10N-AREQ1, L10N-AREQ4. Assumes: D-L10N-3 A for rule 3.

One checker (`just l10n-check`, also a pre-commit hook on catalog files) reads every
PO tree (as PO, and each message as MessageFormat 2), every Fluent tree, the VS Code NLS
and `l10n` files, and `l10n/locales.toml`. The fleet milestones extend it to Slint's
`.po`, `.xcstrings` and `strings.xml`. It fails when:

1. a file does not parse, a message does not parse in its format, or a typed ID (a PO
   `id:` context, a Fluent message ID) does not start with its namespace; literal keys are
   exempt;
2. a locale has a message, variant key or attribute that English does not, a translation
   uses a variable the source message neither uses nor declares, or uses a text argument
   as a number;
3. a locale's file lacks a message English has (a fuzzy entry counts as missing), or a
   message's text equals the English although it is not made only of glossary terms and
   placeholders (a message marked `l10n: same-as-source`, as a PO `#.` comment or a Fluent
   comment, is exempt);
4. a first-wave locale whose directory exists lacks a namespace file English has;
5. a glossary term of an English message is missing from its translation;
6. two literals anywhere in a tree have the same key but different text or context, or,
   for two `tn`, two `tn!` or two `t!`, declare different `vars` names (the error names
   both places), or a template (`templates/*.pot`) or a Rust `en/*.literals.ftl` differs
   from what `just l10n-extract` writes from the current sources.

Fuzzy entries are never shown: the Vite plugin and `ah-l10n`'s build helper leave them
out of the compiled catalogs, and the `files` and `overrides` providers refuse them. That
is a build and run-time rule, not a checker rule, and the tests of L10N.T5 and L10N.T6
prove it.

### Source-code checks

Serves: L10N-AREQ1.

- **Literal strings.** An ESLint rule reports text in JSX and string literals in
  user-facing attributes of WebUI and Electron source, and a `msg.<namespace>` typed
  ID outside the file's namespace. The attributes are `title`, `alt`, `label`,
  `placeholder` and the ARIA text attributes (`aria-label`, `aria-description`,
  `aria-placeholder`, `aria-roledescription`, `aria-valuetext`) on any element, plus a
  component's text props (`text`, `message`, `emptyMessage`, …: a name ending in
  `Label`, `Text`, `Message`, `Title` and the like). A literal counts wherever the
  expression can produce it: both branches of a conditional, both sides of `||` and
  `??`, the right side of `&&`, and a template literal by its fixed text. Strings held
  in variables or objects and text written to the DOM directly are out of the rule's
  reach; an extraction task's reviewer reads for them.
- **Physical direction.** An architecture test beside
  `webui/app/src/architecture/tailwind-colour-classes.test.ts` reports physical-direction
  utilities.
- **Rollout without a shared allowlist.** Both checks apply to every file that imports
  the localization module, so each extraction task turns them on for its own files by
  extracting them, and no task edits a shared list. L10N.T29 extends both to every file
  in the namespace map once all areas are extracted.
- **Counting what is left.** `just l10n-literal-count [--max N] (--namespace <ns> |
<path>)...` runs the literal-string rule on every file of a namespace of the
  namespace map (or under the paths), whether or not it imports the runtime, with
  inline `eslint-disable` comments ignored, and prints the literals per file and in
  total, marking a file that renders text without importing the runtime. An extraction
  task's acceptance is `--max 0 --namespace <its namespace>`, which the lint rule alone
  cannot show.

### Tests

Serves: L10N-AREQ1.

- **English stays the default.** With no `locale` set and `LANG=C`, `POSIX` or unset,
  every surface resolves `en`, and output is byte-identical to today's, so existing
  golden output holds.
- **Pinned test locales.** Test entry points pin the locale (`AH_LOCALE=en` in the Rust
  and shell entry points, `locale: 'en-US'` in Playwright configurations), so a
  developer's own locale never changes a test's result.
- **Negotiation table.** A table test per runtime: `zh-TW` → `en`, `zh-CN` → `zh-Hans`,
  `pt-PT` → `pt-BR`, `de_AT.UTF-8` → `de`, `C.UTF-8` → `en`, an unknown tag → `en`.
- **Pseudo-locale runs.** L10N.T29 renders the WebUI's pages and stories and the
  Electron shell's windows under `en-XA` and `ar-XB` and fails on clipped or
  overlapping text and on elements that do not mirror; the fleet milestones do the
  same for their surfaces.
- **Per-locale smoke.** One page per surface rendered in `de` (long words), `ja`
  (double-width, no spaces) and `bg` (Cyrillic).

## Related documents

What each related document states about localization:

- [WebUI-PRD.md § Accessibility and i18n](WebUI-PRD.md#accessibility-and-i18n): its
  localization line links here.
- [WebUI-Testing-Architecture.md](WebUI-Testing-Architecture.md): the presentation
  helper example lives in `components/task-details/`, imports this spec's WebUI module
  and returns `Msg` values from `msg.taskDetails` typed IDs
  ([Message API](#message-api-source-text-and-typed-ids), [Namespaces](#namespaces)).
- [Docs-Site.status.md](../docs/archive/milestone-status/Docs-Site.md): the open i18n item points
  to [Docs site and agent-harbor.com](#docs-site-and-agent-harborcom) and L10N.T8.
- [VS-Code-Extension-PRD.md § Compatibility](Editor-Support/VS-Code-Extension-PRD.md#compatibility):
  localization sets no engine floor; `vscode.l10n` exists since VS Code 1.73.
- [TUI-Color-Theme.md](TUI-Color-Theme.md): the spinner's `Alt` text is a `tui`
  message.
- `crates/ah-tui/src/settings.rs`, `KeyboardLocalization`: cited in [TUI](#tui);
  replaced in L10N.F1.
- [Prompt-Engineering.md § Open Items](Prompt-Engineering.md#open-items): localization
  of injections is an open item there; this spec proposes keeping text sent to agents in
  English ([Never-localized outputs](#never-localized-outputs)).

The WebUI MVVM rule that ViewModels hold states, not display text
([WebUI-Testing-Architecture.md](WebUI-Testing-Architecture.md)), already agrees with
this spec.

## Implementation

◐ `crates/ah-l10n`, `crates/ah-l10n-macros` and the fixture consumer `crates/ah-l10n-tests`
implement [ah-l10n](#ah-l10n-rust) (L10N.T5); `l10n/tools/l10n_vectors.py` writes
`l10n/key-vectors.toml` and `l10n/pseudo-vectors.toml`; the `locale` and `l10n.dir` keys
are declared ([Configuration.md](Configuration.md)).

The TUI (L10N.F1) is in progress: `ah_tui::l10n` and the keyboard-operation descriptions
are `tui` messages; its other text is not yet, and it neither mirrors under a
right-to-left locale nor lays out double-width text.

The Slint launcher (L10N.F2) is in progress: its `.slint` text is `@tr()` with a German
catalog and the generated pseudo-locale catalogs, and the tray menu's fixed items are
`launcher` messages. Not yet: no `.slint` layout reads `Locale.right-to-left`, so `ar-XB`
is not mirrored; the tray's changing rows (the shortcut failures, "Needs your input",
"Fleet"), its tooltips and the notifications are English; the launcher reads no
configuration file, so the `locale` key reaches it only as `AH_LOCALE`.

Not yet implemented: `webui/shared/src/l10n/` and every surface's catalogs other than the
launcher's German ([Catalog layout](#catalog-layout)).
