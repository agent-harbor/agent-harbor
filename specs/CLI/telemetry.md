# AH CLI: Telemetry

[← Back to CLI Overview](README.md)

---

## Telemetry (`ah telemetry ...`)

Inspect and test OpenTelemetry export (`[telemetry.otel]`). The behavior,
the status files the commands read and the exporter they start are specified in
[OpenTelemetry-Observability-Export.md](../OpenTelemetry-Observability-Export.md)
§ "CLI Diagnostic Surface".

### ah telemetry status

```text
ah telemetry status [--json]

DESCRIPTION
  Show this process's effective [telemetry.otel] table (preset, protocol,
  resolved endpoint, where the table came from, and the error that stops it
  exporting, such as a missing credential variable), then every exporter that
  reported status: the daemon, each recorder and each llm-api-proxy, with its
  queue depth and capacity, exported spans and metric points, dropped items
  per signal and reason, and secret-shield redactions. Exporters whose process
  died are shown stale and left out of the totals.

OPTIONS
  --json    Print the status document as JSON (also the global --json).
```

### ah telemetry test-export

```text
ah telemetry test-export [--json] [--timeout-secs <SECONDS>]

DESCRIPTION
  Send a synthetic ah.campaign -> ah.session -> gen_ai.chat trace, with a
  fresh canary secret in its prompt, through the secret shield and the
  configured exporter. Succeeds when the shield replaced the canary before
  serialization and the collector accepted every span, as
  OpenTelemetry-Observability-Export.md § CLI Diagnostic Surface defines it
  (a partially rejected export fails); fails, saying which check failed,
  otherwise. Never
  contacts anything but the configured endpoint.

OPTIONS
  --json                    Print the result as JSON (also the global --json).
  --timeout-secs <SECONDS>  How long to wait for the collector. Default: 15.
```
