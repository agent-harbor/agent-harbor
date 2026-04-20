# Agent Harbor Platform — Commercial Features Specification

## Product Summary

The Agent Harbor Platform extends the open-source WebUI dashboard with commercial
multi-tenant hosting features: user authentication, team management, usage-based
billing via Stripe, and managed executor rental. These features are architecturally
separate from the core dashboard so that the dashboard can be open-sourced and used
locally without any platform dependencies.

### Related Documents

- **Foundation**: [WebUI-PRD.md](WebUI-PRD.md) — the core dashboard this platform extends
- **Design system**: [Design-System.md](Design-System/Design-System.md) — shared design tokens
- **Design brief**: [Platform-Design-Brief.md](Design-System/Platform-Design-Brief.md) — visual review criteria for platform features
- **Implementation guide**: [How to Add WebUI Features](../../docs/contributors/how-to-add-webui-features.md) — 7-layer development process
- **Visual design iteration**: [How to Iterate on Visual Designs](../../docs/contributors/how-to-iterate-on-visual-designs.md) — screenshot-driven design review workflow
- **Milestones**: [Platform-Commercial.milestones.org](Platform-Commercial.milestones.org) — implementation progress

### Deployment Modes

| Mode                          | Dashboard | Platform Layer | Auth               | Billing |
| ----------------------------- | --------- | -------------- | ------------------ | ------- |
| **Local** (open-source)       | Yes       | No             | None (single-user) | None    |
| **Self-hosted** (enterprise)  | Yes       | Optional       | OIDC/JWT           | BYO     |
| **Hosted** (agent-harbor.com) | Yes       | Yes            | Full               | Stripe  |

The local dashboard is the `ah webui` experience — a single-user, local-first tool.
The platform layer adds everything needed to run a multi-tenant SaaS on top.

### Revenue Streams

1. **Control Plane seats** — Per-user monthly subscription for access to the hosted
   multi-tenant access point (agent-harbor.com). Users on the free tier get limited
   seats; paid tiers unlock more seats and features.

2. **Managed Executor hours** — Per-hour metered billing for executors provisioned
   and managed by the Agent Harbor team. Executors are billed by machine class
   (CPU/RAM/GPU tier) at different hourly rates.

### Architectural Separation — "Feature Slots" Pattern

**One SolidStart app** with thin route shells that lazy-import from an optional
`@agent-harbor/platform` workspace package. In local/open-source mode, the
platform package is absent — route shells gracefully degrade to "upgrade" CTAs.
Navigation is data-driven, not hardcoded.

```
webui/app/src/                   ← open-source dashboard (SolidJS, SolidStart)
  routes/(app)/                  ← task feed, session detail, settings
  routes/portal/                 ← portal routes (core + platform thin shells)
    index.tsx                    ← core: portal dashboard
    api-keys.tsx                 ← core: API key management
    usage.tsx                    ← core: usage stats (enhanced in platform mode)
    team.tsx                     ← thin shell → @agent-harbor/platform
    subscription.tsx             ← thin shell → @agent-harbor/platform
    billing.tsx                  ← thin shell → @agent-harbor/platform
    executors.tsx                ← thin shell → @agent-harbor/platform
    settings.tsx                 ← thin shell → @agent-harbor/platform
  routes/auth/                   ← auth route thin shells
    login.tsx, signup.tsx, ...   ← thin shells → @agent-harbor/platform
  routes/admin/                  ← admin routes (core + platform thin shells)
    customers/                   ← thin shell → @agent-harbor/platform
    revenue.tsx                  ← thin shell → @agent-harbor/platform
  contexts/PlatformContext.tsx   ← capability detection + auth state
  lib/nav-registry.ts            ← data-driven sidebar sections
  components/platform/
    UpgradeCTA.tsx               ← "requires Agent Harbor Platform" component
    PlatformOnly.tsx             ← guard: renders children or UpgradeCTA

platform/                        ← git submodule → github.com/agent-harbor/platform (PRIVATE)
  package.json                   ← @agent-harbor/platform workspace package
  src/
    auth/                        ← OAuth, JWT, sign-up/in implementations
    billing/                     ← Stripe Elements, invoice table, payment methods
    team/                        ← Member management, invitation flows
    subscription/                ← Plan comparison, upgrade/downgrade
    executors/                   ← Managed executor provisioning UI
    admin/                       ← Customer management, revenue dashboard
    nav/platform-nav-items.ts    ← Additional sidebar nav sections
  crates/
    ah-platform-api/             ← Rust: team CRUD, org management, platform endpoints
    ah-billing/                  ← Rust: standalone billing microservice
      src/
        server.rs                ← Axum server on port 4100
        stripe_client.rs         ← Stripe API client (HTTP Basic, form-encoded)
        webhooks.rs              ← Webhook parsing, signature verification, forwarding
        dunning.rs               ← Dunning state machine (5 states)
        usage.rs                 ← Usage event ingestion and aggregation
        checkout.rs              ← Stripe Checkout / Customer Portal sessions
        invoicing.rs             ← Invoice generation and listing
        db.rs                    ← sqlx persistence (PostgreSQL / SQLite)
      tests/
        localstripe_*.rs         ← Integration tests using localstripe mock
    ah-auth/                     ← Rust: OIDC, JWT, session management
```

**How thin shells work:**

```typescript
// routes/portal/team.tsx — ~15 lines, stays in open-source repo
import { lazy, Suspense } from 'solid-js';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

const TeamPage = lazy(() =>
  import('@agent-harbor/platform/team/TeamPage')
    .catch(() => ({ default: () => null }))
);

export default function TeamRoute() {
  return (
    <PlatformOnly feature="teams" featureLabel="Team Management">
      <Suspense><TeamPage /></Suspense>
    </PlatformOnly>
  );
}
```

`<PlatformOnly>` reads `PlatformContext` — if the capability is present, renders
children; otherwise renders `<UpgradeCTA>`.

**How navigation works:**

The portal sidebar reads from a `nav-registry.ts` instead of hardcoded arrays.
Core items (Dashboard, API Keys, Usage, Docs, Support) are always shown. Platform
items (Team, Subscription, Billing, Executors) appear in grouped sections only
when the corresponding capability is detected via `GET /api/v1/platform/capabilities`.

**Open-source separation via git submodule:**

The `platform/` directory is a **git submodule** pointing to a private repo in the
`agent-harbor` GitHub org (`github.com/agent-harbor/platform`). When the main
`agent-harbor` repo is open-sourced, the submodule reference exists in `.gitmodules`
but the private repo is inaccessible to non-team members. The lazy import `.catch()`
in route shells handles the absence gracefully — no build errors, no broken pages.

```
# .gitmodules
[submodule "platform"]
    path = platform
    url = git@github.com:agent-harbor/platform.git
    branch = main
```

For Agent Harbor team members: `git submodule update --init` fetches the platform code.
For open-source users: the submodule directory is empty, the dashboard works standalone.

Route shell files DO stay in the open-source repo — they're tiny, don't expose
business logic, and serve as natural upsell touchpoints.

**What happens at each URL in local mode:**

| URL               | Local mode               | Platform mode                      |
| ----------------- | ------------------------ | ---------------------------------- |
| `/`               | Task dashboard (no auth) | Task dashboard (authenticated)     |
| `/portal`         | Portal dashboard         | Portal dashboard (with plan badge) |
| `/portal/team`    | UpgradeCTA               | Team management                    |
| `/portal/billing` | UpgradeCTA               | Invoices + payment methods         |
| `/auth/login`     | UpgradeCTA               | Login page                         |

No 404s. No broken links. Every URL renders something meaningful.

---

## Pricing Tiers

### Free

- Up to 2 team members (seats)
- Access to hosted control plane
- Bring-your-own executors only (no managed executors)
- Community support
- 100 tasks/month

### Team — $15/seat/month

- Unlimited team members
- Access to hosted control plane
- Managed executor access (billed per-hour separately)
- Priority support
- Unlimited tasks
- RBAC (admin, operator, viewer roles)
- Audit log access

### Enterprise — custom pricing

- Everything in Team
- Dedicated executor pools
- SSO (SAML/OIDC)
- SLA guarantee
- Custom integrations
- Invoice billing (NET-30)

### Managed Executor Pricing (usage-based, all tiers except Free)

| Machine Class | vCPUs | RAM         | Storage     | Rate     |
| ------------- | ----- | ----------- | ----------- | -------- |
| Standard      | 4     | 16 GB       | 100 GB SSD  | $X.XX/hr |
| Performance   | 8     | 32 GB       | 200 GB NVMe | $X.XX/hr |
| High-Memory   | 8     | 64 GB       | 500 GB NVMe | $X.XX/hr |
| GPU (A10G)    | 8     | 32 GB + GPU | 200 GB NVMe | $X.XX/hr |

Billing is per-second with a 1-minute minimum. Idle executors (no active task for

> 30 minutes) are automatically stopped and billing pauses.

---

## Pages and Screens

### 1. Authentication Pages

#### 1.1 Sign Up (`/auth/signup`)

- Email + password form with validation
- OAuth buttons (GitHub, Google, GitLab)
- Terms of service / privacy policy checkbox
- After submit: email verification sent, redirect to `/auth/verify-email`
- If invited: pre-fill email, associate with inviting organization

**REST endpoints:**

- `POST /api/v1/auth/signup` — create account
- `POST /api/v1/auth/oauth/{provider}` — initiate OAuth flow

#### 1.2 Sign In (`/auth/signin`)

- Email + password form
- OAuth buttons (same providers as sign-up)
- "Forgot password?" link
- "Don't have an account? Sign up" link
- After successful auth: redirect to dashboard or original destination

**REST endpoints:**

- `POST /api/v1/auth/signin` — email/password login
- `GET /api/v1/auth/oauth/{provider}/callback` — OAuth callback

#### 1.3 Password Reset (`/auth/reset-password`)

- Email input form → sends reset link
- Reset link page (`/auth/reset-password/:token`) → new password form

**REST endpoints:**

- `POST /api/v1/auth/reset-password` — send reset email
- `POST /api/v1/auth/reset-password/confirm` — set new password

#### 1.4 Email Verification (`/auth/verify-email`)

- "Check your email" message with resend button
- Verification link (`/auth/verify-email/:token`) → auto-verifies, redirects

**REST endpoints:**

- `POST /api/v1/auth/verify-email` — resend verification
- `GET /api/v1/auth/verify-email/:token` — verify email

#### 1.5 Accept Invitation (`/auth/invite/:token`)

- Shows inviting organization name and role
- If already have account: sign in and join
- If new: sign up flow pre-filled, auto-joins org after verification

**REST endpoints:**

- `GET /api/v1/auth/invite/:token` — get invitation details
- `POST /api/v1/auth/invite/:token/accept` — accept invitation

---

### 2. Onboarding

#### 2.1 Onboarding Wizard (`/onboarding`)

Shown after first sign-up (no organization yet). Steps:

1. **Create Organization** — name, slug (auto-generated, editable)
2. **Choose Plan** — Free / Team / Enterprise (contact us)
3. **Payment** (if Team selected) — Stripe Elements card form
4. **Invite Team** (optional) — email addresses + role picker
5. **Connect Executors** — instructions for BYO, or provision managed

After completion, redirects to the main dashboard.

**REST endpoints:**

- `POST /api/v1/orgs` — create organization
- `POST /api/v1/orgs/:orgId/subscription` — create subscription
- `POST /api/v1/orgs/:orgId/invitations` — bulk invite

---

### 3. Portal Pages (authenticated, per-organization)

These extend the existing portal section (`/portal/...`).

#### 3.1 Portal Dashboard (`/portal`) — EXISTING, enhanced

Already implemented. Enhance with:

- Current plan badge and seat usage (3/5 seats used)
- Current billing period cost summary
- Managed executor summary (active rentals, hours this month)

#### 3.2 Team Management (`/portal/team`)

**Members Tab** (default):

- Table: avatar, name, email, role (admin/operator/viewer), joined date, actions
- Role dropdown to change role (admin only)
- Remove member button with confirmation dialog
- "Invite Member" button → opens invite modal

**Pending Invitations Tab**:

- Table: email, role, invited by, sent date, status, actions
- Resend / Revoke buttons
- Invite modal: email input, role selector, send button

**REST endpoints:**

- `GET /api/v1/orgs/:orgId/members` — list members
- `PATCH /api/v1/orgs/:orgId/members/:userId` — update role
- `DELETE /api/v1/orgs/:orgId/members/:userId` — remove member
- `GET /api/v1/orgs/:orgId/invitations` — list pending invitations
- `POST /api/v1/orgs/:orgId/invitations` — send invitation
- `DELETE /api/v1/orgs/:orgId/invitations/:inviteId` — revoke invitation

#### 3.3 Organization Settings (`/portal/settings`)

- Organization name (editable)
- Organization slug (read-only after creation)
- Logo upload
- Default execution settings (default agent, runtime, delivery mode)
- Danger zone: delete organization (requires typing org name to confirm)

**REST endpoints:**

- `GET /api/v1/orgs/:orgId` — get organization details
- `PATCH /api/v1/orgs/:orgId` — update organization
- `DELETE /api/v1/orgs/:orgId` — delete organization

#### 3.4 Subscription & Plan (`/portal/subscription`)

- Current plan card: plan name, price, billing cycle, next renewal date
- Seat usage bar: "5 of 10 seats used"
- "Change Plan" button → plan comparison table with upgrade/downgrade
- Plan change is prorated (Stripe handles proration)
- For Enterprise: "Contact Sales" button instead of self-service

**REST endpoints:**

- `GET /api/v1/orgs/:orgId/subscription` — get current subscription
- `POST /api/v1/orgs/:orgId/subscription` — create subscription
- `PATCH /api/v1/orgs/:orgId/subscription` — change plan
- `DELETE /api/v1/orgs/:orgId/subscription` — cancel subscription

#### 3.5 Billing & Invoices (`/portal/billing`) — EXISTING placeholder, replace

Replaces the current "Coming Soon" placeholder.

**Payment Methods Section:**

- List of payment methods (card brand, last 4, expiry)
- "Add Payment Method" button → Stripe Elements modal
- Set default / remove payment method
- For Enterprise: shows "Invoice billing" instead

**Invoice History Section:**

- Table: invoice number, date, amount, status (paid/pending/failed), actions
- Download PDF button per invoice
- Filter by date range
- Pagination

**Current Period Summary:**

- Seat charges: N seats x $15/seat = $X
- Executor usage: breakdown by machine class, hours, cost
- Total estimated for current period

**REST endpoints:**

- `GET /api/v1/orgs/:orgId/payment-methods` — list payment methods
- `POST /api/v1/orgs/:orgId/payment-methods` — add (returns Stripe SetupIntent client_secret)
- `DELETE /api/v1/orgs/:orgId/payment-methods/:pmId` — remove
- `PATCH /api/v1/orgs/:orgId/payment-methods/:pmId/default` — set default
- `GET /api/v1/orgs/:orgId/invoices` — list invoices
- `GET /api/v1/orgs/:orgId/invoices/:invoiceId/pdf` — download PDF

#### 3.6 Usage Dashboard (`/portal/usage`) — EXISTING, enhance

Currently shows basic stats. Enhance with billing-relevant data:

**Control Plane Usage:**

- Active seats over time (line chart)
- Tasks created per day/week (bar chart)
- API calls per day

**Executor Usage:**

- Hours by machine class (stacked bar chart, per day)
- Active executors over time
- Cost accumulation for current period (line chart)

**Breakdown:**

- By project/workspace
- By team member
- Export CSV button

**REST endpoints:**

- `GET /api/v1/orgs/:orgId/usage` — aggregated usage summary
- `GET /api/v1/orgs/:orgId/usage/seats` — seat usage over time
- `GET /api/v1/orgs/:orgId/usage/executors` — executor usage over time
- `GET /api/v1/orgs/:orgId/usage/export` — CSV export

#### 3.7 Managed Executors (`/portal/executors`)

List and manage executor rentals.

**Active Executors Tab:**

- Table: name, machine class, OS, status (running/stopped/provisioning), uptime, cost so far
- Start / Stop / Terminate actions
- "Provision Executor" button → provisioning modal

**Provisioning Modal:**

- Machine class selector (with specs and hourly rate)
- OS selector (Linux, macOS, Windows)
- Region selector
- Optional: custom name, labels
- Cost estimate before confirm

**History Tab:**

- Past executor rentals with duration and total cost

**REST endpoints:**

- `GET /api/v1/orgs/:orgId/executors` — list managed executors
- `POST /api/v1/orgs/:orgId/executors` — provision new executor
- `POST /api/v1/orgs/:orgId/executors/:execId/stop` — stop
- `POST /api/v1/orgs/:orgId/executors/:execId/start` — start
- `DELETE /api/v1/orgs/:orgId/executors/:execId` — terminate

#### 3.8 API Keys (`/portal/api-keys`) — EXISTING, enhance

Already implemented. Enhance with:

- Show which plan the key belongs to
- Rate limit info per key
- Usage stats per key (requests last 7 days)

---

### 4. Admin Pages (Agent Harbor internal team)

These extend the existing admin section (`/admin/...`).

#### 4.1 Admin Dashboard (`/admin`) — EXISTING, enhance

Enhance with revenue and customer metrics:

- MRR (monthly recurring revenue)
- Total customers / paid customers
- Active managed executors across all tenants
- Revenue trend chart (30/60/90 days)

#### 4.2 Customer Management (`/admin/customers`)

- Table: org name, plan, seats used, MRR, executor spend, status, joined date
- Search and filter by plan, status, revenue
- Click to open customer detail

#### 4.3 Customer Detail (`/admin/customers/:orgId`)

- Organization info and settings
- Subscription details and history
- Member list
- Usage charts
- Invoice history
- Actions: suspend/unsuspend, change plan, apply credit, add note

#### 4.4 Managed Executor Fleet (`/admin/executors`)

- Table of all managed executors across tenants
- Filter by tenant, machine class, status, region
- Utilization metrics
- Provisioning queue
- Actions: force-stop, migrate, resize

#### 4.5 Revenue & Analytics (`/admin/revenue`)

- MRR breakdown: seats vs executor usage
- Customer cohort analysis
- Churn rate
- Revenue per customer distribution
- Upcoming renewals

---

### 5. Standalone Billing Service (`ah-billing`)

#### Architecture

The billing service is a **standalone Rust microservice** (`ah-billing`), following
the same architectural pattern as the Metacraft Labs billing service. It runs as its
own process on a dedicated port, separate from the access point REST server.

```
┌─────────────┐     ┌──────────────┐     ┌─────────────┐
│  WebUI /    │────→│  Access Point │────→│ ah-billing  │
│  Platform   │     │  REST Server  │     │  (port 4100)│
└─────────────┘     └──────────────┘     └──────┬──────┘
                                                 │
                    ┌──────────────┐              │
                    │   Stripe     │←─────────────┘
                    │   (or        │──────────────→│ webhooks
                    │  localstripe)│              POST /api/v1/webhooks/stripe
                    └──────────────┘
```

**Why a standalone service:**

- **Separation of concerns**: Billing logic (subscriptions, dunning, invoicing) is
  complex enough to warrant its own codebase, database, and deployment lifecycle
- **Independent scaling**: Billing handles Stripe webhooks and usage aggregation on
  its own schedule, independent of the access point's task workload
- **Reusability**: The billing service can serve multiple Agent Harbor products or
  future services
- **Testing**: Can be tested in isolation with localstripe, without spinning up the
  full access point stack

**Crate location:** `crates/ah-billing/` (in the platform git submodule)

**Key modules:**

| Module             | Purpose                                                                | Inspired by                               |
| ------------------ | ---------------------------------------------------------------------- | ----------------------------------------- |
| `server.rs`        | Axum HTTP server, route registration                                   | `metacraft-billing/src/server.nim`        |
| `stripe_client.rs` | Stripe API client (HTTP Basic auth, form-encoded)                      | `metacraft-billing/src/stripe_client.nim` |
| `webhooks.rs`      | Stripe webhook parsing, signature verification, event forwarding       | `metacraft-billing/src/webhooks.nim`      |
| `dunning.rs`       | Dunning state machine (Active→PastDue→Restricted→Suspended→Canceled)   | `metacraft-billing/src/dunning.nim`       |
| `usage.rs`         | Usage event ingestion and aggregation                                  | `metacraft-billing/src/usage.nim`         |
| `checkout.rs`      | Stripe Checkout and Customer Portal session creation                   | `metacraft-billing/src/checkout.nim`      |
| `invoicing.rs`     | Invoice generation and listing                                         | `metacraft-billing/src/invoicing.nim`     |
| `db.rs`            | sqlx-based persistence (PostgreSQL in production, SQLite for dev/test) | `metacraft-billing/src/db.nim`            |

**Configuration:**

```toml
[billing]
port = 4100
stripe_secret_key = "sk_..."
stripe_api_url = "https://api.stripe.com"    # or "http://localhost:8420" for localstripe
stripe_webhook_secret = "whsec_..."
database_url = "postgres://..."               # or "sqlite:./billing.db"

[billing.products]
# Agent Harbor products registered with the billing service
control_plane.name = "Agent Harbor Control Plane"
control_plane.stripe_price_id_free = "price_..."
control_plane.stripe_price_id_team = "price_..."

[billing.executor_classes]
standard.name = "Standard (4 vCPU, 16GB)"
standard.stripe_price_id = "price_..."
standard.hourly_rate_cents = 50
performance.name = "Performance (8 vCPU, 32GB)"
performance.stripe_price_id = "price_..."
performance.hourly_rate_cents = 100
```

**Integration with the access point:**

The access point REST server calls the billing service's API for:

- Creating/updating subscriptions when orgs change plans
- Reporting seat counts and executor usage hourly
- Checking subscription status before allowing access (dunning enforcement)
- Creating Stripe Checkout and Customer Portal sessions

The billing service forwards relevant Stripe webhook events to the access point
via configurable webhook URLs (same pattern as metacraft-billing).

#### Stripe Client Pattern (Rust)

Follows the same pattern as `metacraft-billing/src/stripe_client.nim`:

```rust
pub struct StripeClient {
    base_url: String,      // "https://api.stripe.com" or "http://localhost:8420"
    secret_key: String,    // "sk_test_..." or "sk_live_..."
    http: reqwest::Client,
}

impl StripeClient {
    pub fn from_env() -> Self { ... }  // STRIPE_API_URL + STRIPE_SECRET_KEY

    pub async fn request(
        &self, method: Method, path: &str,
        params: &[(&str, &str)],
    ) -> Result<serde_json::Value, StripeError> {
        // HTTP Basic auth: secret_key as username, empty password
        // Content-Type: application/x-www-form-urlencoded
        ...
    }
}
```

#### Integration Testing with localstripe

All billing integration tests use [localstripe](https://github.com/AdrienVerge/localstripe),
a stateful fake Stripe server, following the pattern established in metacraft-billing.

**Test setup:**

```rust
// tests/billing_integration.rs
use ah_billing::StripeClient;

fn localstripe_client() -> StripeClient {
    StripeClient::new(
        "http://localhost:8420",         // localstripe
        "sk_test_localstripe_key",
    )
}

async fn clear_localstripe_state() {
    reqwest::Client::new()
        .delete("http://localhost:8420/_config/data")
        .send().await.unwrap();
}
```

**CI pipeline:**

```yaml
services:
  localstripe:
    image: adrienverge/localstripe
    ports: ['8420:8420']

steps:
  - name: Billing integration tests
    env:
      STRIPE_API_URL: http://localhost:8420
      STRIPE_SECRET_KEY: sk_test_localstripe
      STRIPE_WEBHOOK_SECRET: whsec_test_localstripe
    run: cargo test -p ah-billing --features integration-tests
```

**Webhook signature verification** follows the metacraft-billing pattern: secrets
starting with `whsec_test_` bypass HMAC validation, allowing direct event injection
in tests without computing real signatures.

#### Dunning State Machine

Follows the same 5-state model as metacraft-billing:

```
Active → PastDue (grace, 0-7 days) → Restricted (7-21 days) → Suspended (21-90 days) → Canceled
   ↑         │                              │                          │
   └─────────┴──────────────────────────────┴──────────────────────────┘
                        payment succeeds → back to Active
```

| State      | Days past due | User can...             | Behavior                                         |
| ---------- | ------------- | ----------------------- | ------------------------------------------------ |
| Active     | 0             | Full access             | Normal operation                                 |
| PastDue    | 0-7           | Full access             | Grace period, reminder emails                    |
| Restricted | 7-21          | View only, no new tasks | Cannot create tasks or provision executors       |
| Suspended  | 21-90         | Read-only               | Cannot access dashboard, data preserved          |
| Canceled   | >90           | None                    | Subscription canceled, data retention per policy |

#### Stripe Objects Mapping

| Agent Harbor Concept        | Stripe Object                              |
| --------------------------- | ------------------------------------------ |
| Organization                | Customer                                   |
| Plan (Free/Team/Enterprise) | Product + Price (recurring)                |
| Seat                        | Subscription Item (metered, per-seat)      |
| Executor hour               | Subscription Item (metered, usage-based)   |
| Machine class               | Product (one per class) + Price (per-hour) |
| Invoice                     | Invoice (auto-generated by Stripe)         |
| Payment method              | PaymentMethod (via SetupIntent)            |

#### Webhook Events

The platform server listens on `POST /api/v1/webhooks/stripe` for:

| Event                           | Action                                          |
| ------------------------------- | ----------------------------------------------- |
| `checkout.session.completed`    | Activate subscription, update org status        |
| `invoice.paid`                  | Mark invoice as paid in local DB                |
| `invoice.payment_failed`        | Notify org admins, set grace period             |
| `customer.subscription.updated` | Sync plan changes (up/downgrade)                |
| `customer.subscription.deleted` | Handle cancellation, revoke access after period |
| `payment_method.attached`       | Update local payment method records             |

#### Usage Reporting

A background job runs every hour:

1. Count active seats per org → report to Stripe via `subscription_items.create_usage_record`
2. Sum executor-seconds per org per machine class → report to Stripe
3. Stripe aggregates usage and generates invoices at period end

#### Idempotency

All Stripe API calls use idempotency keys derived from `{orgId}:{action}:{timestamp}`.
Webhook handlers are idempotent — duplicate events are detected via `event.id` dedup.

---

### 6. Database Schema Additions

These tables are added to the existing multi-tenant schema (see Proposed-Database-Schema.md):

```sql
-- Organization (extends tenants table with billing fields)
ALTER TABLE tenants ADD COLUMN stripe_customer_id TEXT;
ALTER TABLE tenants ADD COLUMN plan TEXT NOT NULL DEFAULT 'free';
ALTER TABLE tenants ADD COLUMN plan_seats_limit INTEGER NOT NULL DEFAULT 2;
ALTER TABLE tenants ADD COLUMN billing_email TEXT;
ALTER TABLE tenants ADD COLUMN trial_ends_at TIMESTAMPTZ;

-- Users (new table — the tenants table represents orgs, users are members)
CREATE TABLE users (
    id TEXT PRIMARY KEY,                    -- UUID
    email TEXT NOT NULL UNIQUE,
    email_verified BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash TEXT,                     -- NULL for OAuth-only users
    name TEXT NOT NULL,
    avatar_url TEXT,
    oauth_provider TEXT,                    -- github, google, gitlab
    oauth_provider_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Organization membership (join table: users <-> tenants)
CREATE TABLE org_members (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'viewer',    -- admin, operator, viewer
    invited_by TEXT REFERENCES users(id),
    joined_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(org_id, user_id)
);

-- Invitations
CREATE TABLE invitations (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'viewer',
    token TEXT NOT NULL UNIQUE,
    invited_by TEXT NOT NULL REFERENCES users(id),
    expires_at TIMESTAMPTZ NOT NULL,
    accepted_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Subscriptions (local mirror of Stripe state)
CREATE TABLE subscriptions (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_subscription_id TEXT NOT NULL UNIQUE,
    stripe_price_id TEXT NOT NULL,
    plan TEXT NOT NULL,                     -- free, team, enterprise
    status TEXT NOT NULL,                   -- active, past_due, canceled, trialing
    current_period_start TIMESTAMPTZ NOT NULL,
    current_period_end TIMESTAMPTZ NOT NULL,
    cancel_at_period_end BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Payment methods (local cache)
CREATE TABLE payment_methods (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_payment_method_id TEXT NOT NULL UNIQUE,
    card_brand TEXT,
    card_last4 TEXT,
    card_exp_month INTEGER,
    card_exp_year INTEGER,
    is_default BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Invoices (local cache for fast listing)
CREATE TABLE invoices (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_invoice_id TEXT NOT NULL UNIQUE,
    number TEXT,
    amount_due INTEGER NOT NULL,           -- cents
    amount_paid INTEGER NOT NULL,          -- cents
    currency TEXT NOT NULL DEFAULT 'usd',
    status TEXT NOT NULL,                  -- draft, open, paid, void, uncollectible
    period_start TIMESTAMPTZ NOT NULL,
    period_end TIMESTAMPTZ NOT NULL,
    pdf_url TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Managed executor rentals
CREATE TABLE managed_executors (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    machine_class TEXT NOT NULL,            -- standard, performance, high-memory, gpu
    os TEXT NOT NULL,                       -- linux, macos, windows
    region TEXT NOT NULL,
    name TEXT,
    status TEXT NOT NULL DEFAULT 'provisioning',  -- provisioning, running, stopped, terminated
    provisioned_at TIMESTAMPTZ,
    terminated_at TIMESTAMPTZ,
    hourly_rate_cents INTEGER NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Executor usage records (for billing aggregation)
CREATE TABLE executor_usage_records (
    id BIGSERIAL PRIMARY KEY,
    org_id TEXT NOT NULL REFERENCES tenants(id),
    executor_id TEXT NOT NULL REFERENCES managed_executors(id),
    period_start TIMESTAMPTZ NOT NULL,
    period_end TIMESTAMPTZ NOT NULL,
    duration_seconds INTEGER NOT NULL,
    reported_to_stripe BOOLEAN NOT NULL DEFAULT FALSE,
    stripe_usage_record_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
```

---

### 7. Security Considerations

- **Auth tokens**: Short-lived JWTs (15min) + refresh tokens (7 days, rotated on use)
- **Password hashing**: Argon2id with OWASP-recommended parameters
- **OAuth**: Server-side flow only (no implicit grant)
- **CSRF**: SameSite=Strict cookies + CSRF token for state-changing forms
- **Rate limiting**: Auth endpoints rate-limited per IP (5 attempts/min for login)
- **Stripe webhooks**: Verified via `stripe-signature` header with webhook secret
- **PII handling**: Minimal PII stored locally; Stripe holds payment details
- **Org isolation**: All platform queries scoped by org_id (extends existing TenantContext)
- **Invitation tokens**: Cryptographically random, single-use, 7-day expiry

---

### 8. Feature Flags for Deployment Mode

The platform detects its deployment mode and conditionally enables features:

```toml
[platform]
mode = "hosted"  # "local" | "self_hosted" | "hosted"

[platform.auth]
provider = "builtin"  # "builtin" | "oidc"
oidc_issuer = ""
oidc_client_id = ""

[platform.billing]
enabled = true
stripe_secret_key = "sk_..."
stripe_webhook_secret = "whsec_..."
stripe_publishable_key = "pk_..."

[platform.executors]
managed_enabled = true
```

| Feature           | Local            | Self-hosted     | Hosted        |
| ----------------- | ---------------- | --------------- | ------------- |
| Dashboard         | Yes              | Yes             | Yes           |
| Auth              | No (single-user) | Optional (OIDC) | Yes (builtin) |
| Team management   | No               | Optional        | Yes           |
| Billing / Stripe  | No               | No              | Yes           |
| Managed executors | No               | No              | Yes           |
| Usage tracking    | Basic            | Yes             | Yes           |
| Admin panel       | No               | Yes             | Yes           |
