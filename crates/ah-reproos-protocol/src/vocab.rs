// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The closed vocabularies of the ReproOS agent integration protocol.
//!
//! Every enum here mirrors one in the reference implementation
//! (reprobuild `libs/repro_agent_protocol/src/repro_agent_protocol/types.nim`)
//! with the same wire spellings and, where it matters, the same declaration
//! order: grants sort by `CapabilityKind` declaration order first, so a
//! reordered variant would change every `PlanId` a provider computes.
//! An unknown spelling is a refusal, never a default (spec I-AGT-9).

use crate::error::{Refusal, RefusalReason};

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            /// Every variant, in declaration (and therefore sort) order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The normative wire spelling.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $wire),+
                }
            }

            /// Parse a wire spelling; an unknown one refuses with `reason`.
            pub fn parse_or(s: &str, reason: RefusalReason) -> Result<Self, Refusal> {
                match s {
                    $($wire => Ok($name::$variant),)+
                    _ => Err(Refusal::new(reason, format!("unknown value {s:?}"))),
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

wire_enum! {
    /// Operation families (spec §"Operation families"), versioned `<family>.v1`.
    Family {
        Invocation => "invocation",
        Intent => "intent",
        Ownership => "ownership",
        Checkout => "checkout",
        Source => "source",
        Build => "build",
        Plan => "plan",
        Test => "test",
        Preview => "preview",
        Approval => "approval",
        Generation => "generation",
        Remix => "remix",
    }
}

wire_enum! {
    /// The closed v1 capability vocabulary (spec §"Capabilities").
    CapabilityKind {
        ContextActiveApp => "context.active-app",
        ContextPackage => "context.package",
        ContextFile => "context.file",
        ContextSelection => "context.selection",
        ContextScreenshot => "context.screenshot",
        WorkspaceCreate => "workspace.create",
        SourceRead => "source.read",
        SourceWrite => "source.write",
        BuildRun => "build.run",
        TestRun => "test.run",
        DebugAttach => "debug.attach",
        PreviewRun => "preview.run",
        DesktopAutomate => "desktop.automate",
        NetworkEgress => "network.egress",
        CredentialsUse => "credentials.use",
        SystemGeneration => "system.generation",
        RemixPublish => "remix.publish",
    }
}

wire_enum! {
    /// The operations a plan may contain.
    OperationKind {
        OwnershipResolve => "ownership.resolve",
        CheckoutCreate => "checkout.create",
        CheckoutReapply => "checkout.reapply",
        SourceRead => "source.read",
        SourceWrite => "source.write",
        SourceList => "source.list",
        SourceDiff => "source.diff",
        BuildRun => "build.run",
        TestRun => "test.run",
        PreviewStart => "preview.start",
        PreviewStop => "preview.stop",
        GenerationStage => "generation.stage",
        GenerationActivate => "generation.activate",
        GenerationRollback => "generation.rollback",
        RemixCapture => "remix.capture",
        RemixExport => "remix.export",
        RemixSubmit => "remix.submit",
        RemixCompose => "remix.compose",
    }
}

wire_enum! {
    /// Per-operation execution status in a `plan.execute` response.
    OpStatus {
        Completed => "completed",
        Failed => "failed",
        NotRun => "not-run",
    }
}

impl OperationKind {
    /// The family an operation belongs to; a host serves it only when that
    /// family was negotiated in `hello`.
    pub fn family(self) -> Family {
        use OperationKind::*;
        match self {
            OwnershipResolve => Family::Ownership,
            CheckoutCreate | CheckoutReapply => Family::Checkout,
            SourceRead | SourceWrite | SourceList | SourceDiff => Family::Source,
            BuildRun => Family::Build,
            TestRun => Family::Test,
            PreviewStart | PreviewStop => Family::Preview,
            GenerationStage | GenerationActivate | GenerationRollback => Family::Generation,
            RemixCapture | RemixExport | RemixSubmit | RemixCompose => Family::Remix,
        }
    }
}
