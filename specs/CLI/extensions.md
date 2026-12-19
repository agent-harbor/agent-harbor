# AH CLI: Extensions Management

[← Back to CLI Overview](README.md)

---

## Extensions Management (`ah extensions ...`)

Extensions are named packages bundling skills, MCP servers, plugins, required credentials, and UI surfaces into reusable units, translated into each agent's native format at launch and synced to executors.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the CLI commands, exit codes, and flag mappings for managing Extensions. For package manifests, security sandboxing, and trust tier validation, see the domain specification: [Extensions.md](../Extensions.md).

```text
ah extensions [--json] <SUBCOMMAND>

DESCRIPTION
  Manage Extensions — unified add-on units bundling agent-affecting capabilities (skill
  files, MCP servers, plugins, and credentials) and workspace UI surfaces (`[[ui_plugins]]`),
  translated to each agent's native format at launch and synced to the executor. Enablement
  and per-extension options are managed via configuration — the `extensions.<name>.enabled` and
  `extensions.<name>.options.<key>` keys of the `extensions` config fragment, sourced across
  the database scopes (tenant / team / workspace / repo) and config-file layers.
```

### ah extensions list

```text
ah extensions list [OPTIONS]

DESCRIPTION
  List available and default-enabled Extensions by scope, each with its enablement state.
  A disabled Extension (whose offered catalog entry was removed) is displayed with its
  `disabled_reason` and remediation text, never silently dropped.

OPTIONS
  --scope <SCOPE>              Filter by scope (tenant, team, workspace, repo)
  --installed                  Show only locally cached/installed Extensions
  --active                     Show Extensions enabled for the current workspace
  --category <CATEGORY>        Show only Extensions whose manifest declares the category
  --json                       Output the list in structured JSON format
```

Each listed Extension — installed, or built in and installed by default — shows
where it comes from (`installed`, or `built-in ah-lib://extensions/<name>
(<tier>)`), the slots it provides, whether the configuration enables it, and the
origin of its `extensions.<name>.enabled` key. `--json` carries the same rows
under `extensions` beside the `default`, `installed` and `builtins` name lists.
A built-in that cannot be read is reported on standard error, not listed.

### ah extensions info

```text
ah extensions info <NAME[@VERSION]> [OPTIONS]

DESCRIPTION
  Show an Extension's manifest: title, readme, skills, MCP servers, plugins, UI plugins,
  required credentials, options schema, declared capabilities, session effects, and — when
  the Extension is disabled — its remediation instructions.

OPTIONS
  --json                       Output metadata as JSON
```

### ah extensions add

```text
ah extensions add <NAME> [OPTIONS]

DESCRIPTION
  Enable an Extension by setting `extensions.<NAME>.enabled = true` in the `extensions`
  fragment at the chosen scope. Repo-scope enablement propagates to every workspace
  including the repo.

OPTIONS
  --from <PATH>                Add/install from a local file or directory
  --scope <SCOPE>              Scope to update (tenant, team, workspace, repo; default: tenant)
  --yes                        Bypass interactive confirmation for unsigned sources under warn policy
```

### ah extensions remove

```text
ah extensions remove <NAME> [OPTIONS]

DESCRIPTION
  Disable an Extension by clearing or setting `extensions.<NAME>.enabled = false` in the
  `extensions` fragment at the chosen scope.

OPTIONS
  --scope <SCOPE>              Scope to update (tenant, team, workspace, repo; default: tenant)
```

### ah extensions options

```text
ah extensions options <NAME> --set KEY=VALUE [OPTIONS]

DESCRIPTION
  Configure extension options via `extensions.<NAME>.options.<KEY>`. Keys and value types
  are validated against the manifest's `[[options]]` schema; `secret-ref` options resolve
  to vault credentials rather than plaintext values. The values are stored in the daemon
  database (`AH_DAEMON_DB_PATH`, else `$AH_HOME/daemon.sqlite`), the database every launch
  reads its configuration layers from (the REST server's and `ah agent start`'s); before
  2026-10-30 they went to the CLI's own `state.db`, where no launch read them.

OPTIONS
  --set <KEY=VALUE>            Option key and value (repeatable); KEY=@<file> reads
                               the value from a file (a `json` option's JSON text)
  --scope <SCOPE>              Scope to update (tenant, team, workspace, repo; default: tenant)

EXAMPLES
  ah extensions options repo-stats --set project=storefront --set window=90d --scope repo
  ah --api-base-url https://hub.example:8443 extensions options promotion-monitor \
     --set campaigns=@campaigns.json
```

☐ In Remote Mode (`--api-base-url`, 2026-12-17, PMON-M8), the command writes
through `PUT /api/v1/extensions/{name}/options` on that server, with the
caller's login. It writes nothing locally. The server validates the values
against the manifest: a plugin's `json` option against its `schema`
([Plugin-Framework § Publishing options to a server](../Plugin-Framework.md#publishing-options-to-a-server)).
A refusal prints the key and the schema error and exits non-zero.

### ah extensions install

```text
ah extensions install <NAME[@VERSION]> [OPTIONS]

DESCRIPTION
  Fetch a signed Extension from the Marketplace registry, verify its signature against
  configured trust anchors, and add it to the local cache.

OPTIONS
  --from <PATH>                Install from a local source package or directory
  --force                      Re-download and build even if already present in cache
```

☐ On a server whose plugins directory is read-only, or that runs its plugin
host as a separate service (the fleet hub), `ah extensions install` and an
update of an Extension that carries `[[ui_plugins]]` are refused with
`plugins-dir-read-only`, naming the directory, and nothing changes
([Plugin-Framework § The packaged plugin host](../Plugin-Framework.md#the-packaged-plugin-host)).
Its plugins change only with a new Agent Harbor package.

### ah extensions grants

```text
ah extensions grants [TARGET] list <NAME>
ah extensions grants [TARGET] approve <NAME> --part <TYPE>:<ID> [--capability <ACCESS>]...
ah extensions grants [TARGET] deny <NAME> --part <TYPE>:<ID>
ah extensions grants [TARGET] revoke <NAME> --part <TYPE>:<ID> --capability <ACCESS>

DESCRIPTION
  Read and change an installed Extension's capability grants in the server's
  organization owner grants record (Extensions.md § Capability-bearing parts and
  grants), over the REST API (`/api/v1/extensions/<name>/grants`). Changing a grant
  needs the organization owner or operator role.

  list     Each capability-bearing part (`ui-plugin:<path>` with its plugin id,
           `mcp-server:<name>`, ...), its state (`granted`, `grant-blocked`,
           `not-selected`) and each access it requests, intent forms included,
           marked approved or not and required or optional.
  approve  Approve everything the part requests, or, with `--capability`, exactly
           the listed accesses (narrowing the part's approval to them).
  deny     Approve nothing of the part; a part with required requests becomes
           `grant-blocked`.
  revoke   Remove one access from the part's approval; the next use of it is
           refused.

  An access is `<capability>=<scope JSON>`, the form `list` prints, e.g.
  `intent.session.open-popup={"kind":"intent-sessions","sessions":"viewed"}`.

TARGET
  --server <NAME|URL>, --remote-server <NAME|URL>, --api-key, --bearer-token, --team
                               As for every REST-backed command; without one, the local
                               daemon's server.
```

Installing an Extension on a server goes through
`POST /api/v1/extensions/install`, which takes the approvals with it
([REST API](../REST-Service/API.md) § Extensions); these verbs change them
afterwards.

### ah extensions publish

```text
ah extensions publish <PATH> [OPTIONS]

DESCRIPTION
  Publish a signed Extension package to the configured Marketplace registry (requires the
  `publication.approve` grant).
```

An Extension that declares `[[site_packs]]` is refused here, outward and with
`--org-internal` alike: it leaves the workspace only through
`ah extensions site-pack`, which waits for a person's approval of each pack's
exact version.

### ah extensions site-pack

```text
ah extensions site-pack promote <DIR> [--org-set <DIR>] [--as <PUBLISHER>]
ah extensions site-pack publish <DIR> --marketplace <REGISTRY> [--org-set <DIR>] [--as <PUBLISHER>]
ah extensions site-pack history <EXTENSION> [--org-set <DIR>]

DESCRIPTION
  `promote` adds the site-pack Extension at <DIR> (for example a pack an agent wrote
  in the workspace's tools/) to the organization's set, <workspace>/.ah/org/extensions by
  default, once a person holding `org.change` approved each pack's exact version for
  that set. Until then it raises the approval request (or names the pending one),
  writes nothing and exits non-zero; run it again after the approval.

  `publish` sends the Extension to the registry at <REGISTRY> once each pack's exact
  version is in the organization's set with an approved promotion and a person holding
  `publication.approve` approved it for that registry. Until then it raises the
  approval request, sends nothing and exits non-zero.

  `history` prints every version of the Extension's packs in the organization's set:
  its hash, the approval request and the person who approved it.

  With --json, a refusal prints {"status": "refused", "code", "message",
  "approvalRequests"} before exiting non-zero.
```

The formats, the gates and why each uses its grant are in
[Extensions → Promotion and publication](../Extensions.md#promotion-and-publication-sp2).

### Planned Changes: Enabled Practices

✓ **Per-scope enable and disable** (Enabled-Practices EP1). Two subcommands
write only an Extension's enablement key. They are the CLI form of the per-scope
toggles in the [Practices view](../Enabled-Practices.md#the-practices-view):

```text
ah extensions enable <NAME> [OPTIONS]
ah extensions disable <NAME> [OPTIONS]

DESCRIPTION
  `enable` writes `extensions.<NAME>.enabled = true` and `disable` writes
  `extensions.<NAME>.enabled = false` in the `extensions` fragment at the chosen
  scope. With `--clear`, either command removes the key at that scope instead, so the
  effective value is inherited from lower-precedence scopes or the built-in default.

OPTIONS
  --scope <SCOPE>              Configuration file to update (user, repo, repo-user; default: user)
  --clear                      Remove the key at the scope instead of writing it

EXAMPLES
  ah extensions disable spec-driven-development --scope repo
  ah extensions enable agents-branch-workflow --scope repo
```

They differ from `add` and `remove`. `add` brings an Extension into the local store,
under the trust policy, before enabling it. `remove` also clears the
`extensions.<NAME>.disabled` state and can purge the package. `enable` and
`disable` install, verify and purge nothing, and they never touch the disabled
state. A built-in Extension that is enabled by default can be turned off only by an
explicit `false`, because its default is the lowest-precedence value of the key.
`disable` writes that `false`; clearing a key cannot write it.

The scopes are the configuration files `add` and `remove` write: the user file,
the repository's `.agents/config.toml` (`repo`) and `.agents/config.user.toml`
(`repo-user`), the latter two found from `--repo`. They are written through the
compare-and-swap configuration writer, which keeps a dotfiles-managed symlink;
`--clear` also drops an `[extensions.<NAME>]` table it leaves empty. The
database scopes are written by the WebUI and the REST defaults endpoint
([Enabled Practices → Where the WebUI writes](../Enabled-Practices.md#where-the-webui-writes)).

`enable` refuses an Extension that is neither installed nor built in, and either
command refuses a name the `[extensions]` section reserves
([Extensions → Reserved names](../Extensions.md#reserved-names)). Either command
refuses to write (or, with `--clear`, delete) a key that a more foundational scope
pins — on the key itself, on `[extensions.<NAME>]` or on `[extensions]`; the pin
masks the key out of every scope above it, so the written value could never take
effect — with the refusal every configuration writer reports, naming the key, the
target scope, the pinning scope and the pinned path
(`Cannot set 'extensions.<NAME>.enabled' in repo scope: it is enforced by the user scope's pin on 'extensions', which a repo value cannot override`;
[Configuration → Admin-enforced values](../Configuration.md#admin-enforced-values)).
Either command also
refuses a write that would make enablement resolution fail for that scope. The
refusal reports the exclusive-slot, contract, `depends_on` or `conflicts` failure
with the origins of the keys involved
([Extensions → Slots](../Extensions.md#slots)); a failure the configuration
already had before the write does not refuse it. Every refusal leaves the file
unchanged. To switch the provider of an exclusive slot, `disable` the current
provider at the scope, then `enable` the new one.

✓ **Category filter.** `ah extensions list --category <CATEGORY>` lists only the
Extensions whose manifest declares that category; an unregistered category is
refused. The registered categories are `practice`, `workspace-template`,
`saas-connector` and `department-preset`
([Extensions → Categories](../Extensions.md#categories)).

### Operational Notes

- The offered Marketplace catalog is refreshed as part of the general server configuration reload (`ah config reload`).
- `ah extensions connector-gateway` is the stdio MCP proxy that enforces a SaaS connector's `[connector_policy]` tool tiers; the launch path runs every connector's MCP server behind it ([CLI: Proposals](proposals.md#ah-extensions-connector-gateway)).
- Per-task overrides on agent-launch commands use `--with <ext>` and `--without <ext>`; `ah task create` accepts `--with`. A SaaS connector or department preset named by `--with` also enables its transitive `depends_on` Extensions ([Department SaaS Connectors](../Department-SaaS-Connectors.md)).

---

[← Back to CLI Overview](README.md)
