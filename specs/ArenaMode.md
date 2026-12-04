# Arena Mode

Arena mode enables blind, head-to-head comparison of AI models. Users work with
anonymized model outputs, then select a winner — building the ELO rating system
that powers Agent Harbor's public leaderboards.

## Overview

Arena mode is **not a separate UI mode** — it is a selection option within the
standard model picker. When a user selects an arena option instead of a specific
model, the system pairs two models of comparable strength and presents their
outputs side-by-side without revealing which model produced which output.

After the task completes (or at any point during execution), the user picks a
winner. This vote updates each model's ELO rating, which feeds into the public
leaderboards at [agent-harbor.com](https://agent-harbor.com).

## Arena Options in the Model Picker

Arena options appear at the **top** of the model picker dropdown, separated from
individual models by a divider. They replace the old toggle-button approach.

| Option                | Pairing Strategy                                                                          |
| --------------------- | ----------------------------------------------------------------------------------------- |
| **Arena High Effort** | Pairs two top-tier models (highest ELO in the relevant category). Best for hard problems. |
| **Arena Balanced**    | Pairs models with the closest ELO ratings. The default — prevents mismatches.             |
| **Arena Low Cost**    | Pairs budget-friendly models (lowest cost per token). Good for simple tasks.              |
| **Arena Random**      | Truly random pairing from all available models. Disables ELO-based matching.              |

### Why ELO-Based Pairing Matters

Pairing a top-tier model (e.g., Claude Opus) against a budget model (e.g.,
Claude Haiku) on a hard task wastes the user's time — the outcome is
predictable. ELO-based pairing ensures both models have a realistic chance of
winning, making the comparison informative and the user's time well-spent.

### Behavior

- When an arena option is selected, the agent selector badge shows
  **"Arena: Balanced ×2"** (or the selected mode name) instead of specific agent names.
- **Minimum count of 2**: Arena mode spawns a pair of agents for comparison.
  The count can be increased (e.g., 4 for two concurrent arena battles), but
  decrementing below 2 removes the arena selection entirely.
- Arena selection is **mutually exclusive** with individual agent selection.
- The actual agent pairing is determined **server-side at task launch time**,
  using the latest ELO ratings for the relevant category.
- Agent identities are **revealed only after** the user picks a winner.
- Deselecting the arena option returns to normal single/multi-agent selection.

## Categories

ELO ratings are tracked independently per category. The category is determined
by the task context:

| Category          | Context                                                | Leaderboard URL              |
| ----------------- | ------------------------------------------------------ | ---------------------------- |
| **Coding**        | Tasks in code repositories                             | `/leaderboard/coding`        |
| **Chat**          | Ad-hoc questions in the Chat/Research Arena            | `/leaderboard/chat`          |
| **Deep Thinking** | Questions using extended reasoning (Think/XThink/Deep) | `/leaderboard/deep-thinking` |
| **Research**      | Research-oriented queries                              | `/leaderboard/research`      |

### Coding Sub-Categories

For coding tasks, ELO ratings are further broken down by:

- **Programming language**: Rust, TypeScript, Python, Go, Java, C/C++, Ruby
- **Task type**: Bug Fix, Feature, Refactor, Test Writing

The language and task type are inferred from the repository contents and the
user's prompt.

## ELO Rating System

Standard ELO calculation, same as chess:

- **Initial rating**: 1500 for all models in all categories
- **K-factor**: 32
- **Result scoring**:
  - Winner: 1.0, Loser: 0.0
  - Tie: 0.5 each
  - "Both bad": 0.5 each (neither model performed well)
- **Storage**: All ELO ratings are tracked server-side by the platform.
  Full AHR sessions are submitted for fraud analysis before scoring.
- **History**: Rating snapshots over time for trend visualization

### ELO Formula

```
Expected score: E_A = 1 / (1 + 10^((R_B - R_A) / 400))
New rating:     R_A' = R_A + K × (S_A - E_A)
```

Where `R_A` and `R_B` are current ratings, `S_A` is the actual score (1/0/0.5),
and `K = 32`.

## Voting Flow

### Coding Tasks (Task Feed / Task Details)

1. User selects an arena option from the model picker (e.g., "Arena Balanced")
2. User writes task prompt and submits
3. System launches two sessions with anonymized models (Model A / Model B)
4. Task details page shows side-by-side activity timelines
5. After both complete, a vote bar appears: **A is better** / **B is better** /
   **Tie** / **Both bad**
6. User votes → models are revealed → ELO changes displayed

### Chat/Research Arena (`/arena/chat`)

1. User writes a question, selects thinking level and arena mode
2. Clicks "Battle!" — two anonymized responses stream side-by-side
3. After both complete, vote bar appears
4. User votes → reveal panel shows model names, providers, and ELO delta

### When an answer does not complete

Each side of a battle ends **completed**, **failed** (the provider returned an
error, or the session or stream broke) or **timed out**; the user may also
**cancel** a battle before both sides end. The vote bar needs both sides
completed. A battle in which either side ends otherwise ends with no vote: the
side that did not complete says why in its pane, nothing is revealed, no ELO
changes, and the page offers **New battle** and, for a failure or a time-out,
**Retry** (the same prompt as a new battle). This holds for coding tasks and for
the Chat/Research Arena alike.

## Thinking Levels

For Chat/Research Arena, users can control the reasoning depth:

| Level          | Description                           | Example Models                               |
| -------------- | ------------------------------------- | -------------------------------------------- |
| **Instant**    | Standard speed, no extended reasoning | Default mode for all models                  |
| **Think**      | Moderate chain-of-thought             | Claude with thinking, o1-mini                |
| **XThink**     | Extended reasoning budget             | Claude with extended thinking, o1            |
| **Deep Think** | Maximum reasoning depth               | ChatGPT Pro o3, Gemini DeepThink, Grok Heavy |

Thinking level affects which models are eligible for pairing. "Deep Think"
restricts the pool to models that support extended reasoning.

## Leaderboards

Public leaderboards at agent-harbor.com display aggregated ELO ratings. See
[WebUI-PRD.md](WebUI-PRD.md#leaderboard-pages) for the detailed leaderboard UI
specification.

**Common features across all leaderboards:**

- Table columns: Rank (medal for top 3), Model, Provider, ELO, Battles, Win
  Rate, Trend (7-day ELO change)
- Provider badges with brand colors (Anthropic, OpenAI, Google, xAI, DeepSeek,
  Alibaba)
- Time range filter: All Time / Last 30 Days / Last 7 Days
- Sortable columns (ELO descending by default)

## API Endpoints

All arena and leaderboard APIs are **platform-only**. There is no local ELO
tracking — full AHR (Agent Harbor Recording) sessions are submitted to the
platform server for analysis (including fraud detection), and only the
platform server tracks ELO ratings and maintains leaderboards.

**Platform API** (see [platform/specs/Platform-API.md](../platform/specs/Platform-API.md)):

| Method | Path                               | Description                                      |
| ------ | ---------------------------------- | ------------------------------------------------ |
| POST   | `/api/v1/arena/battles`            | Start a new arena battle                         |
| POST   | `/api/v1/arena/battles/:id/vote`   | Submit vote, returns model reveals               |
| POST   | `/api/v1/arena/battles/:id/submit` | Submit full AHR session for analysis and scoring |
| GET    | `/api/v1/arena/battles`            | List battle history                              |
| GET    | `/api/v1/leaderboard/:category`    | Get leaderboard for a category                   |
| GET    | `/api/v1/arena/stats`              | Global arena statistics                          |

## Cross-References

- [WebUI-PRD.md](WebUI-PRD.md) — UI specification for arena pages, model picker
  integration, and leaderboard views
- [Platform-Commercial.md](Platform-Commercial.md) — Platform-wide leaderboard
  aggregation (commercial feature)
