# AH CLI: Execution Profiles

[← Back to CLI Overview](README.md)

---

## 25) Execution Profiles (`ah execution-profile`)

Commands for [shared execution profiles](../Execution-Profiles.md):
`[execution-profiles.<name>]` tables that describe how one run executes.

### ah execution-profile preview

```text
ah execution-profile preview [NAME] [OPTIONS]

DESCRIPTION
  Resolve a profile — and optionally explicit overrides and an inline launch —
  to its contract, and print the resolved fields with the layer each came from,
  the pinned sandbox profile, the workspace, the dependency closure (each
  repository with the reason it was added and whether the repository grant
  covers it), the executor requirements, the credential references,
  capabilities and standing approvals (each entry with every layer that set it,
  and a note when a layer drops it), the
  revision the profile would publish as, and field-level
  diagnostics.

  The preview is pure: nothing is fetched, cloned, run, released or created.
  With a server (--remote-server or a configured remote-server) it calls
  POST /api/v1/execution-profiles/preview and resolves the server's
  configuration for your team. Without one it resolves this checkout's
  configuration and plans the closure, through the workspace materializer's
  sandboxed `plan`, from the snapshot `ah workspace materialize` resolved for
  the commit the checkout's HEAD names now; when there is none (never
  resolved, or HEAD moved since) the closure is reported as unavailable.

  Exits non-zero when the contract has an error diagnostic.

ARGUMENTS
  NAME                       The profile. Omitted: preview the anonymous profile
                             of --launch-file alone.

OPTIONS
  --workspace <ID|NAME>      The workspace whose configuration scope the profile
                             resolves in (server previews)
  --revision <sha256:…>      Preview a published revision instead of live
                             configuration (server previews)
  --set <FIELD=VALUE>        An explicit override, repeatable. VALUE is JSON or a
                             string; FIELD may name an `executor.` or `tools.`
                             key (`--set max-runtime=20m`,
                             `--set 'executor.required-hosts=["gpu-1"]'`)
  --launch-file <PATH>       An inline launch (a CreateTaskRequest JSON document)
                             normalized to an anonymous profile; a field it sets
                             that the profile also sets without --set is an
                             ambiguous-field error
  --materializer <ID>        The project materializer that plans the closure
                             (local previews; default: plain-git)
  --format <text|json>       Output format (default: text); json prints the
                             ExecutionProfilePreview document
  --remote-server <URL>      Server to preview on
  --bearer-token <TOKEN>     Bearer credential
  --api-key <KEY>            API-key credential
  --team <TEAM_ID>           Active-team hint
```

### ah execution-profile publish

```text
ah execution-profile publish NAME [OPTIONS]

DESCRIPTION
  Publish the profile as an immutable revision of your team on the server
  (POST /api/v1/execution-profiles/{name}/publish). The workspace is stored by
  its identity and the sandbox profile pinned to its catalog revision; the same
  definition published again is the same revision. Needs permission to manage
  the team's resources, which is also what writing a standing approval into the
  profile needs (Execution Profiles, Standing approvals). A profile with error
  diagnostics is refused with them. A standing-approvals entry is published as
  written; an entry the launch will drop (an unknown key, or one reaching a
  high-risk action) is reported as a warning, from the capability policy and
  the installed connectors the server can read.

OPTIONS
  --workspace <ID|NAME>      The workspace whose configuration scope the profile
                             resolves in
  --format <text|json>       Output format (default: text)
  --remote-server <URL>      Server to publish on (default: the configured
                             server, then a running local daemon)
  --bearer-token, --api-key, --team
```

### ah execution-profile revision

```text
ah execution-profile revision REVISION [OPTIONS]

DESCRIPTION
  Show a published revision of your team
  (GET /api/v1/execution-profile-revisions/{revision}), verified against its
  content address.

OPTIONS
  --format <text|json>       Output format (default: json)
  --remote-server, --bearer-token, --api-key, --team
```
