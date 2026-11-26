# Acquiring Compute

When a fleet is short of compute, the right answer depends on who is asking. A
student with one laptop, a person with a rack of second-hand servers at home, a
startup with cloud credits, a team inside a company with a procurement
department, and a lab that may not let code leave its building all face the
same signal and should do very different things. No formula serves all of them.

So Agent Harbor splits the work:

- **Agent Harbor measures.** It records which resource limited the fleet, for how
  long, in which pool, and what each machine, rental and subscription cost per
  session-hour delivered
  ([Balance-Model.md](../../specs/Fleet-Balance/Balance-Model.md),
  [Fleet-Economics.md](../../specs/Fleet-Balance/Fleet-Economics.md)).
- **The workspace decides how to act on the measurements.** It keeps a
  **compute acquisition document**: what this person or team considers, what
  agents may do about it on their own, and what people do. The template is
  [`templates/Compute-Acquisition.md`](../templates/Compute-Acquisition.md).
- **Agents apply judgement.** An agent running an acquisition review reads the
  measurements and the document, and writes a recommendation that follows the
  document's procedures. It weighs circumstances no table anticipated. The
  document tells it what matters. It does not hand it an equation to evaluate.

This guide is for writing that document: the possibilities to consider, the
measurements to name, and the procedures to define.

## Before writing: ask

Do not write the document from inference. Its contents are the developer's or
the team's decisions about money, hardware and risk, and an agent that guesses
them will be trusted by the next agent. Ask the questions in
[What to establish](#what-to-establish). Where an answer is missing, write the
section as a proposal, marked as such, and raise it in the inbox.

## What to establish

### The situation

- **Who pays, and from which budget**: personal money, a company card, a
  procurement process with purchase orders, grants, cloud credits that expire.
- **Capital or operating expense.** Some can buy machines and not rent them,
  some the reverse. Depreciation, tax treatment and asset tracking can decide
  the question before any measurement does.
- **Physical constraints**: space, power, cooling, noise, network uplink, and
  who can install and repair a machine.
- **Lead times**: same-minute rental, days for a dedicated server, weeks for an
  order, months for procurement.
- **Data constraints**: whether code and credentials may leave the premises or
  a jurisdiction, and whether rented compute must be confidential (attested TEE
  guests, [Hub-Trust.md](../../specs/Hub-Trust.md)).
- **Platform needs**: macOS, Windows, specific architectures, GPUs. These are
  often the scarce pools, and the options for them differ sharply.
- **Time.** Operating machines takes someone's hours. Say whose, and whether
  those hours count as a cost.

### The options

List the ones this workspace considers, and say which are ruled out and why:

| Option                                | Typical fit                                                    | Watch for                                               |
| ------------------------------------- | -------------------------------------------------------------- | ------------------------------------------------------- |
| Use idle machines already owned       | Workstations idle at night, colleagues' machines, old hardware | Owner consent, power, security of personal machines     |
| Free up existing executors            | Disk cleanup, stuck sessions, misconfigured caps               | Usually the cheapest step, and should always come first |
| Buy new machines                      | Steady demand over months; macOS when it is needed constantly  | Lead time, space, power, resale value, operator time    |
| Buy used or refurbished machines      | Budget homelabs, CPU-heavy work                                | Power efficiency, reliability, parts                    |
| Colocation                            | Owned hardware without home power or noise limits              | Monthly fees, remote hands, access                      |
| Dedicated servers rented by the month | Steady Linux demand without capital expense                    | Commitment period, provisioning time                    |
| On-demand cloud VMs                   | Bursty demand, cloud credits                                   | Egress, idle charges, quota limits on the account       |
| Spot or preemptible instances         | Interruptible work such as hunts and test runs                 | Session loss on preemption; needs resumable sessions    |
| Agent Harbor managed executors (TEE)  | Bursty or confidential work, OSes the fleet lacks              | Per-minute cost at steady load, hub trust level         |
| CI runner capacity                    | Teams whose CI fleet idles outside working hours               | Contention with CI, isolation                           |

### The measurements

Name the measurements the review consults and how to read them. Agent Harbor
provides these ([Fleet-Economics.md → Measures](../../specs/Fleet-Balance/Fleet-Economics.md#measures)):

- hours each pool was compute-bound, and by how many sessions (unmet demand);
- utilization and cost per session-hour of each owned host, rental and
  subscription;
- the cost of idle rentals and of quota lost at reset;
- whether the shortage was steady or came in bursts.

Then say, in prose, how this workspace reads them. "Steady shortage in the macOS
pool over a quarter justifies discussing a purchase." "Never buy for a shortage
seen only during one campaign." "Count my own hours at nothing; I enjoy it."
Include thresholds only where the workspace really means them. A threshold
written to make a document look rigorous will be applied rigidly.

The workspace may add measurements of its own, such as power meter readings,
invoices, or a spreadsheet of hardware quotes, with where an agent finds them.

### The agentic procedures

What agents may do without asking, and what they prepare for a person:

- **When a review runs**: on a schedule, when a pool has been compute-bound for
  some period, before a known campaign, or only on request.
- **What a review produces**: a written recommendation with the measurements it
  relied on, the options compared, and its reasoning, filed where the document
  says.
- **Research**: whether agents may look up current prices, read vendor pages,
  and compare offers, and what sources they should prefer.
- **Rentals**: whether automatic renting is enabled and within which caps. That
  is the configuration policy
  ([Compute-Remedies.md → Rental policy](../../specs/Fleet-Balance/Compute-Remedies.md#rental-policy)),
  and the document says why it is set the way it is.
- **Preparation**: drafting purchase requests, filling a procurement form,
  preparing a machine's enrollment, writing a retirement plan for an old host.
- **Limits**: what an agent must never do. Examples are placing an order,
  committing to a contract, or retiring a machine someone else uses.

### Reading sellers' and providers' sites: reuse before you write

Research reads dealers, marketplaces and hosting providers' pages. An agent
takes the cheapest source that works, in this order (SITE-AREQ6 in
[Extensions.md](../../specs/Extensions.md)), and the document can narrow it:

1. **An API, or what the seller emails.** A provider's API, a saved-search or
   price alert, or a quote in the organization's mailbox needs no browser.
2. **An installed site pack.** `ah extensions list` shows each Extension with
   the site packs it declares. Packs for sites used worldwide, such as a large
   hosting provider's public server pages, ship bundled with Agent Harbor and
   stay disabled until a person enables them; the agent asks for one to be
   enabled (`ah extensions enable <extension>`) rather than writing its own.
3. **A Marketplace pack** for a regional dealer or classifieds site; the agent
   proposes installing it.
4. **Its own tool, shaped as a site pack from the start** (an Extension with a
   `[[site_packs]]` entry in the workspace's `tools/`: domains, login method,
   the site's terms posture, fixtures, a health check), so a person can review
   it, its health check runs with the real-site suite, and it can be promoted
   or published without a rewrite.

Each site's mode binds the agent. A site whose terms forbid agents is
`operator-only`: the agent sends it no request and only reads the alert mail it
sends. eBay is one (its pack ships that way); an agent watching eBay reads the
saved-search and price alerts that reach the mailbox and leaves the site to the
person. A site that allows reading but restricts automated messaging is
`read-only`: the agent may read listings but not contact sellers through the
site, so it writes from the organization's mailbox instead.

### The human procedures

- **Who decides**, and who must be consulted.
- **How a decision is recorded**: in the document's decision log, an issue, a
  procurement ticket.
- **Who places the order, receives the hardware, installs it, and enrolls it**,
  and who retires and wipes old machines.
- **How often the document itself is reviewed.**

### Delivery and hosting details

When a review recommends buying, colocating or leasing a machine, Agent Harbor
prepares the order itself and raises it as an approval request
([Compute-Remedies.md → Prepared orders](../../specs/Fleet-Balance/Compute-Remedies.md#7-prepared-orders)).
A person completes it, unless the operator granted the session the payment
capability and, for a contract, a lease or colocation, the signing capability
too, and the order fits within both grants' limits; with payment alone such an
order still waits for a person. Retiring a machine is always a person's step
([Fleet-Economics.md](../../specs/Fleet-Balance/Fleet-Economics.md)).
Where the machine goes comes from this document, never from the agent, so a
section headed `Delivery details` (for a purchase) and one headed
`Hosting details` (for colocation or a lease) list it as `- Label: value`
bullets:

```markdown
## Delivery details

- Recipient: Example Receiving Desk
- Address: 1 Example Street, Example City

## Hosting details

- Facility: Example Colo Hall 1
```

Without the section an order needs, no order is prepared and the answer says
which section to add.

## Where the document lives

Anywhere the agents can read it. A team keeps it in the workspace's repository.
A person whose fleet spans many workspaces keeps it with their own
configuration, for example in their dotfiles. Point Agent Harbor at it:

```toml
# user scope, or the workspace's configuration
[fleet.compute-acquisition]
guide-path = "~/dotfiles/docs/compute-acquisition.md"
```

With no document configured, an acquisition review states the measurements,
recommends nothing beyond the free remedies, and asks the developer to write
one. It cites this guide.

## How agents use the document

- Read it whole before a review, together with its decision log. Earlier
  decisions and their reasons are the best evidence of how this workspace
  weighs things.
- Treat its stated rules as binding and its preferences as weights.
- When the measurements point somewhere the document did not anticipate, say
  so, recommend within the document's limits, and propose an amendment rather
  than acting outside them.
- Never take a step the document reserves for a person, whatever the
  measurements show.
