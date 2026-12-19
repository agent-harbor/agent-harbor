// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub Copilot cloud agent (`specs/Cloud-Environments.md` § Per-service
//! routes; `specs/3rd-Party-Agents/GitHub-Copilot-Coding-Agent.md`).
//!
//! * `.github/workflows/copilot-setup-steps.yml` (committed): the
//!   `copilot-setup-steps` job checks out the repository, restores the
//!   bundle with the credential from the Agents secret, and runs the
//!   on-start commands in a login shell, where the activated bundle is on
//!   `PATH`
//!   (<https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent/customize-the-agent-environment>);
//! * `settings/COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS`: the repository
//!   variable that adds the declared hosts to the agent's firewall, when
//!   the level is `limited` and hosts are declared.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::{Destination, GENERATED_NOTICE, RenderedArtifact, artifact, setting};
use crate::access::AccessFragment;
use crate::declaration::{DeclaredEnvironment, NetworkLevel};

const WORKFLOW_PATH: &str = ".github/workflows/copilot-setup-steps.yml";
const FIREWALL_VARIABLE: &str = "COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS";

/// `text` as the lines of a YAML literal block at `indent` spaces.
fn literal_block(out: &mut String, text: &str, indent: usize) {
    for line in text.lines() {
        if line.is_empty() {
            out.push('\n');
        } else {
            let _ = writeln!(out, "{:indent$}{line}", "");
        }
    }
}

pub(super) fn render(
    env: &DeclaredEnvironment,
    access: &AccessFragment,
) -> (String, BTreeMap<String, RenderedArtifact>) {
    let settings = env.services.copilot.clone().unwrap_or_default();
    // `Declaration::parse` refuses a Copilot service without a repository.
    let repo = settings.repo.clone().or_else(|| env.repos.first().cloned()).unwrap_or_default();
    let runs_on = settings.runs_on.as_deref().unwrap_or("ubuntu-latest");
    let mut artifacts = BTreeMap::new();

    let mut y = String::new();
    let _ = writeln!(y, "# {GENERATED_NOTICE}");
    let _ = writeln!(
        y,
        "# Environment {}: bundle {} (family {}).",
        env.name, env.bundle.selector, env.bundle.family
    );
    y.push_str("name: Copilot Setup Steps\n");
    y.push_str("on:\n  workflow_dispatch:\n");
    for event in ["push", "pull_request"] {
        let _ = writeln!(y, "  {event}:\n    paths:\n      - {WORKFLOW_PATH}");
    }
    y.push_str("jobs:\n  copilot-setup-steps:\n");
    let _ = writeln!(y, "    runs-on: {runs_on}");
    y.push_str("    permissions:\n      contents: read\n    steps:\n");
    y.push_str("      - name: Check out the repository\n        uses: actions/checkout@v4\n");
    let _ = writeln!(y, "      - name: Restore bundle {}", env.bundle.selector);
    y.push_str("        shell: bash\n");
    if let Some(secret) = &access.secret {
        let _ = writeln!(y, "        env:");
        let _ = writeln!(y, "          {secret}: ${{{{ secrets.{secret} }}}}");
    }
    y.push_str("        run: |\n");
    literal_block(&mut y, "set -euo pipefail", 10);
    literal_block(&mut y, &access.text, 10);
    if !env.on_start.is_empty() {
        y.push_str("      - name: On-start\n");
        y.push_str("        shell: bash -leo pipefail {0}\n");
        y.push_str("        run: |\n");
        literal_block(&mut y, &env.on_start.join("\n"), 10);
    }
    artifacts.insert(WORKFLOW_PATH.to_string(), artifact(y, Destination::Commit));

    if env.network.level == NetworkLevel::Limited && !env.network.hosts.is_empty() {
        artifacts.insert(
            format!("settings/{FIREWALL_VARIABLE}"),
            artifact(
                format!("{}\n", env.network.hosts.join(",")),
                setting(&format!("repository variable {FIREWALL_VARIABLE}")),
            ),
        );
    }
    (repo, artifacts)
}
