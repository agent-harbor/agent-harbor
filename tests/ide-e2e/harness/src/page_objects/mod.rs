// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use anyhow::Result;

use crate::host::EditorHost;

macro_rules! page_object_stub {
    ($name:ident) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq)]
        pub struct $name;

        impl $name {
            pub async fn parse<H>(_host: &mut H) -> Result<Self>
            where
                H: EditorHost + ?Sized,
            {
                Ok(Self)
            }
        }
    };
}

page_object_stub!(SidePanel);
page_object_stub!(HeaderRow);
page_object_stub!(ActiveTasksSection);
page_object_stub!(FocusedTaskHeader);
page_object_stub!(ActivityTimeline);
page_object_stub!(ActivityCard);
page_object_stub!(TaskEntryView);
page_object_stub!(ReplyOverlay);
page_object_stub!(Notifications);
