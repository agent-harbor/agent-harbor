// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-reprobuild-materializer` — the Reprobuild project materializer. Reads
//! one protocol request on stdin and writes one response on stdout
//! (`specs/Workspace-Repositories.md` §"Project materializer protocol").

fn main() {
    let code = ah_project_materializer::adapter::serve(
        &ah_reprobuild_materializer::ReprobuildMaterializer,
        std::io::stdin().lock(),
        std::io::stdout().lock(),
    );
    std::process::exit(code);
}
