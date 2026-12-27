<!-- cspell:words menuitemradio -->

## ChatGPT Intelligence Mode for `ah ask --deep-think`

> **Status:** Draft (2026-12-24). Not approved. The contents of the allow-list
> (see [Open owner decisions](#open-owner-decisions)) are the operator's to set.

### Purpose

`ah ask --service chatgpt --deep-think` asks ChatGPT for the strongest reasoning
mode the account offers (today the "Pro" entry of the page's _Intelligence_
menu). Reviews run in a weaker mode have produced inappropriate suggestions, so a
review that was meant for the strongest mode must never run in another one,
and a person reading the result must be able to tell which mode produced it.

### Requirements

1. **Record the mode.** Every `ah ask --deep-think` delivery record carries the
   label of the Intelligence-menu entry that was selected, exactly as the page
   shows it, and the label of the entry that was already selected before the
   command changed it.
2. **Allow-list.** The operator sets a list of accepted labels (a configuration
   value, not a constant in the code). Before the prompt is sent, the command
   compares the selected label with the list. A label that is not on the list
   stops the command with a failure that names the label and the list. Nothing
   is sent. There is no fallback to another mode.
3. **Name the cause when selection fails.** When the menu has no entry that
   matches, the failure message lists every entry the selector saw, and says
   whether the page also showed a usage-limit notice (with its reset time when
   the page gives one). A person or a driver can then tell waiting from fixing.
4. **Empty list is a refusal, not a pass.** With no allow-list configured,
   `--deep-think` fails with a message that says the list is unset. It does not
   accept whatever the page offers.
5. **Probe.** The campaign probe (one short prompt per profile) records the
   selected label too, so a menu that was renamed shows up in the probe log
   before a review round is queued.

### Failure modes this closes

- The page renames or reorders the menu: the selector finds nothing, or finds a
  different entry. Today it reports an element-not-found error that does not say
  what the menu holds. With requirement 3 it lists the entries.
- The account's Pro usage limit is reached and the page hides the entry. With
  requirement 3 the message says so.
- A future change makes the selector match a weaker entry. With requirements 1
  and 2 the command stops before sending.

### Testing

- A unit test per requirement against recorded menu fixtures (renamed entry,
  missing entry, usage-limit notice, label off the list, empty list).
- A live probe per profile is a manual step; it is not part of the automated
  suite, because it needs a signed-in browser profile.

### Open owner decisions

- **Allow-list contents.** Which labels are accepted. The operator has asked for
  the strongest mode ("Pro"), and has named a model called "Astra 6.3" that the
  author could not verify; the exact label strings are theirs to give.
- **Where the list lives.** A per-user configuration key, or a per-profile key.
  The author's recommendation is per-user, with a per-profile override.

### Related

- [`ah browser`](Browser-Command.md) drives the same profiles.
- The issue
  `issues/2026-12-02-ah-ask-deep-think-cannot-select-the-chatgpt-pro-mode-on-any-profile-so-spec-reviews-have-stopped.org`
  records the failure that motivates this note.
