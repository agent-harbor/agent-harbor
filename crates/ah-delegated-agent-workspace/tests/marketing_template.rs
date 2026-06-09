// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for the F.3 workspace materializer using a
//! marketing-agent workspace template fixture.
//!
//! The fixture mirrors the shape from `Delegated-Agent-Layer.md`'s
//! worked example: an AGENTS.md, a tone-guide markdown file, and a
//! (stubbed) sparse clone of the product docs.

use std::path::PathBuf;
use std::sync::Arc;

use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{
    ContentFormat, WorkspaceTemplate, WorkspaceTemplateComponent,
};
use chrono::Utc;
use tempfile::TempDir;

fn marketing_template() -> WorkspaceTemplate {
    let now = Utc::now();
    WorkspaceTemplate {
        id: "tpl-marketing".into(),
        tenant_id: "tenant-acme".into(),
        name: "acme-mastodon-marketing".into(),
        description: Some("Promotes Acme product docs on Mastodon".into()),
        components: vec![
            WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "# Acme Growth Agent\n\nPromote Acme tooling.\n".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            },
            WorkspaceTemplateComponent::LiteralFile {
                path: "docs/tone-guide.md".into(),
                content: "# Tone\n\nFriendly, technical, no hype.\n".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            },
            WorkspaceTemplateComponent::RepoClone {
                url: "https://github.com/acme/product-docs".into(),
                r#ref: "main".into(),
                sparse_paths: Some(vec!["docs/public/**".into()]),
                target_subdir: "docs/product".into(),
                depth: Some(1),
                submodules: false,
            },
        ],
        ephemeral_dirs: vec!["notes/".into()],
        created_by_ah_user_id: "user-1".into(),
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn marketing_template_materializes_complete_tree() {
    let tmp = TempDir::new().unwrap();
    let git = Arc::new(StubGitRunner::with_file_drop(
        PathBuf::from("docs/public/index.md"),
        b"# Product Docs\n".to_vec(),
    ));
    let m = Materializer::new(
        Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
        Arc::new(StubKbResolver::default()),
        git.clone(),
        Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
    );

    let tpl = marketing_template();
    let ws = m.materialize(&tpl, tmp.path(), "session-1").await.unwrap();

    // Literal files present with correct content.
    let agents = std::fs::read_to_string(ws.root.join("AGENTS.md")).unwrap();
    assert!(agents.contains("Acme Growth Agent"));
    let tone = std::fs::read_to_string(ws.root.join("docs/tone-guide.md")).unwrap();
    assert!(tone.contains("Friendly, technical"));

    // Sparse-clone target exists, with the stub-dropped file.
    assert!(ws.root.join("docs/product").is_dir());
    assert!(ws.root.join("docs/product/docs/public/index.md").exists());

    // Ephemeral dir created.
    assert!(ws.root.join("notes").is_dir());

    // Git runner was called with the expected args.
    let calls = git.calls();
    assert_eq!(calls.len(), 1);
    let c = &calls[0];
    assert_eq!(c.url, "https://github.com/acme/product-docs");
    assert_eq!(c.r#ref, "main");
    assert_eq!(
        c.sparse_paths.as_deref(),
        Some(&["docs/public/**".into()][..])
    );
    assert_eq!(c.depth, Some(1));
    assert!(!c.submodules);
    assert_eq!(c.target_dir, ws.root.join("docs/product"));

    // No env-var or tmpfs side channels (template doesn't use SecretRef).
    assert!(ws.env.is_empty());
    assert!(ws.tmpfs_mounts.is_empty());
}

#[tokio::test]
async fn marketing_template_two_sessions_produce_same_tree() {
    let tmp_a = TempDir::new().unwrap();
    let tmp_b = TempDir::new().unwrap();
    let make = || {
        Arc::new(StubGitRunner::with_file_drop(
            PathBuf::from("docs/public/index.md"),
            b"# Product Docs\n".to_vec(),
        ))
    };
    let m_a = Materializer::new(
        Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
        Arc::new(StubKbResolver::default()),
        make(),
        Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
    );
    let m_b = Materializer::new(
        Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
        Arc::new(StubKbResolver::default()),
        make(),
        Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
    );

    let tpl = marketing_template();
    let ws_a = m_a.materialize(&tpl, tmp_a.path(), "s").await.unwrap();
    let ws_b = m_b.materialize(&tpl, tmp_b.path(), "s").await.unwrap();

    let collect = |root: &std::path::Path| -> Vec<(PathBuf, Vec<u8>)> {
        let mut acc = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let rel = p.strip_prefix(root).unwrap().to_path_buf();
                    let c = std::fs::read(&p).unwrap();
                    acc.push((rel, c));
                }
            }
        }
        acc.sort();
        acc
    };
    assert_eq!(collect(&ws_a.root), collect(&ws_b.root));
}
