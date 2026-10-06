# `--executor` is accepted, carried, and silently ignored outside hosted BYO deployments

|             |                                                                          |
| ----------- | ------------------------------------------------------------------------ |
| Status      | open                                                                     |
| Recorded    | 2026-10-06                                                               |
| Observed in | agent-harbor, agentic-UX M9 verification pass                            |
| Area        | `ah-rest-server` task creation (`handlers::tasks::create_task`)          |

## Observed

`ah session new --executor <id>` carries the target to the server as the
`agentHarbor.executorId` placement label. The server reads that label in
`handlers::tasks::requested_hosted_executor_id`, but only inside the
`hosted_byo_native` branch:

```rust
let hosted_byo_native = matches!(executor_engine, TaskExecutorEngineConfig::Native)
    && state.config.deployment_mode == DeploymentMode::MultiTenant
    && state.config.platform.enabled
    && state.config.platform.byo_executor_enabled;
…
let hosted_byo_executor_id = if hosted_byo_native {
    let requested_executor_id = requested_hosted_executor_id(&request.labels);
```

In any other deployment the label is **dropped without a word** and the
session is created by the server's own local path. Measured against a live
single-user access point (`ah webui --host 127.0.0.1 --port <p>`, SQLite):

```
$ ah session new "Summarize the token refresh path." --executor linux-01 \
    --agent claude --no-record --no-sandbox --json
{ "task_id": …, "session_ids": ["9228533e-…"], "status": "queued", … }     # 0.3s

$ curl -s $BASE/api/v1/sessions/9228533e-…
  "task":    { "labels": { "agentHarbor.executorId": "linux-01" } },
  "runtime": { "type": "local" },
  "workspace": { "mountPath": "/tmp/workspace" },
```

The label is on the task row; the session ran on the server. Nothing in the
response, the exit status or the server log says the target was not honoured.

The client-side capability gate cannot catch this: `linux-01` is in the
inventory the server itself served, is reported `entitled: true`, and
satisfies the request's capabilities. Only the server knows it is not going to
read the label.

This is the failure shape agentic-UX M9 exists to remove, read from the other
end. M9's own text now carries the hosted qualifier, and this is the residual
it names.

## Expected

A deployment that will not honour an executor target should refuse a task that
names one, before the task row is created, in the same place and the same
style as the hosted arm's "Requested BYO executor 'X' is not active for this
tenant" — e.g. "this deployment does not place work on named executors
(hosted BYO placement is not enabled)". Accepting a placement instruction and
discarding it is the one behaviour a caller cannot work around.

## Notes

Only `ah`'s `--executor` and the hosted PostgreSQL cells write this label
today (`grep agentHarbor.executorId`); the WebUI does not. So the refusal has
a small blast radius, but it does change a route whose hosted cells need the
PostgreSQL environment, which is why the M9 verification pass filed it rather
than taking it.
