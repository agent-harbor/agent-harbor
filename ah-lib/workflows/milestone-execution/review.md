Review the implementation of milestone {{MILESTONE_ID}} from `{{MILESTONE_FILE}}` through
the lens of {{REVIEW_LENS}}.

You are one of several independent reviewers. Review the work on its own merits and do not
assume another reviewer has covered anything — reviewers who defer to each other produce
correlated blind spots, which is exactly what running several of you is meant to avoid.

A finding is **blocking** when the milestone should not close until it is fixed. Everything
else is a note. Be honest about which is which in both directions: a blocking defect filed
as a note lets broken work close, and a note inflated to blocking burns an implementation
cycle for nothing.

## Required output

Write `{{OUTPUT_PATH}}`:

```json
{
  "blocking": ["<a defect that must be fixed before this milestone closes>"],
  "notes": ["<worth saying, but not a reason to hold the milestone>"]
}
```
