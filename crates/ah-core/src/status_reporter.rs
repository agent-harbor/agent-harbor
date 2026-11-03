// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent status reporter: maps task events to channel messages with suppression.

use crate::communication::{
    AgentStatusEvent, ChannelError, ChannelMessage, ChannelRouter, MessageId, Urgency,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Notification preferences for controlling which events are delivered.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotificationPreferences {
    /// Minimum urgency level to deliver (events below this are suppressed).
    pub min_urgency: Option<Urgency>,
    /// Only deliver events in these categories (empty = all).
    pub categories: HashSet<String>,
    /// Quiet hours (events below Critical urgency are suppressed).
    pub quiet_hours: Option<QuietHours>,
}

/// Quiet hours configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuietHours {
    /// Start hour (0-23).
    pub start_hour: u8,
    /// End hour (0-23).
    pub end_hour: u8,
}

/// Maps agent status events to channel messages and routes them with suppression.
pub struct StatusReporter {
    router: ChannelRouter,
    preferences: NotificationPreferences,
}

impl StatusReporter {
    /// Create a new status reporter with the given router and preferences.
    pub fn new(router: ChannelRouter, preferences: NotificationPreferences) -> Self {
        Self {
            router,
            preferences,
        }
    }

    /// Create with default preferences (deliver everything).
    pub fn with_router(router: ChannelRouter) -> Self {
        Self::new(router, NotificationPreferences::default())
    }

    /// Report an agent status event. Returns None if the event was suppressed.
    pub fn report(&self, event: &AgentStatusEvent) -> Option<Result<MessageId, ChannelError>> {
        let (urgency, category, title, content) = match event {
            AgentStatusEvent::Working { task_id, detail } => (
                Urgency::Low,
                "task_progress",
                format!("Working on task {task_id}"),
                detail.clone(),
            ),
            AgentStatusEvent::Waiting { task_id, reason } => (
                Urgency::Normal,
                "feedback_requested",
                format!("Waiting: task {task_id}"),
                reason.clone(),
            ),
            AgentStatusEvent::Completed { task_id, summary } => (
                Urgency::Normal,
                "task_completed",
                format!("Task {task_id} completed"),
                summary.clone(),
            ),
            AgentStatusEvent::Failed { task_id, error } => (
                Urgency::High,
                "task_failed",
                format!("Task {task_id} failed"),
                error.clone(),
            ),
            AgentStatusEvent::Heartbeat { status } => (
                Urgency::Low,
                "heartbeat",
                "Heartbeat".to_string(),
                status.clone(),
            ),
        };

        // Apply suppression
        if self.should_suppress(urgency, category) {
            return None;
        }

        let message = ChannelMessage {
            id: MessageId::new(),
            content,
            urgency,
            title: Some(title),
            category: Some(category.to_string()),
            conversation: None,
        };

        Some(self.router.route(&message))
    }

    /// Check if an event should be suppressed based on preferences.
    fn should_suppress(&self, urgency: Urgency, category: &str) -> bool {
        // Check minimum urgency
        if let Some(ref min) = self.preferences.min_urgency {
            if urgency < *min {
                return true;
            }
        }

        // Check category filter
        if !self.preferences.categories.is_empty()
            && !self.preferences.categories.contains(category)
        {
            return true;
        }

        // Check quiet hours (suppress below Critical)
        if let Some(ref quiet) = self.preferences.quiet_hours {
            if urgency < Urgency::Critical && is_quiet_hour(quiet) {
                return true;
            }
        }

        false
    }
}

fn is_quiet_hour(quiet: &QuietHours) -> bool {
    let now_hour = {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        ((secs % 86400) / 3600) as u8
    };

    if quiet.start_hour <= quiet.end_hour {
        now_hour >= quiet.start_hour && now_hour < quiet.end_hour
    } else {
        // Wraps midnight (e.g., 22:00 - 08:00)
        now_hour >= quiet.start_hour || now_hour < quiet.end_hour
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::communication::ChannelRouter;

    fn test_reporter(prefs: NotificationPreferences) -> StatusReporter {
        let router = ChannelRouter::cli_only();
        StatusReporter::new(router, prefs)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_status_reporter_task_completed() {
        let reporter = test_reporter(NotificationPreferences::default());
        let event = AgentStatusEvent::Completed {
            task_id: "task-1".to_string(),
            summary: "All tests pass".to_string(),
        };
        let result = reporter.report(&event);
        assert!(result.is_some(), "Completed event should not be suppressed");
        assert!(result.unwrap().is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_status_reporter_task_failed() {
        let reporter = test_reporter(NotificationPreferences::default());
        let event = AgentStatusEvent::Failed {
            task_id: "task-2".to_string(),
            error: "Compilation error in main.rs".to_string(),
        };
        let result = reporter.report(&event);
        assert!(result.is_some());
        assert!(result.unwrap().is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_status_suppression_min_urgency() {
        let prefs = NotificationPreferences {
            min_urgency: Some(Urgency::High),
            ..Default::default()
        };
        let reporter = test_reporter(prefs);

        // Low urgency working event should be suppressed
        let working = AgentStatusEvent::Working {
            task_id: "task-1".to_string(),
            detail: "Still compiling".to_string(),
        };
        assert!(
            reporter.report(&working).is_none(),
            "Low urgency should be suppressed with min=High"
        );

        // Normal urgency completed event should also be suppressed
        let completed = AgentStatusEvent::Completed {
            task_id: "task-1".to_string(),
            summary: "Done".to_string(),
        };
        assert!(
            reporter.report(&completed).is_none(),
            "Normal urgency should be suppressed with min=High"
        );

        // High urgency failed event should NOT be suppressed
        let failed = AgentStatusEvent::Failed {
            task_id: "task-1".to_string(),
            error: "Build failed".to_string(),
        };
        assert!(
            reporter.report(&failed).is_some(),
            "High urgency should NOT be suppressed with min=High"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_status_suppression_category_filter() {
        let mut categories = HashSet::new();
        categories.insert("task_failed".to_string());
        categories.insert("feedback_requested".to_string());
        let prefs = NotificationPreferences {
            categories,
            ..Default::default()
        };
        let reporter = test_reporter(prefs);

        // task_completed not in filter -- suppressed
        let completed = AgentStatusEvent::Completed {
            task_id: "task-1".to_string(),
            summary: "Done".to_string(),
        };
        assert!(reporter.report(&completed).is_none());

        // task_failed in filter -- delivered
        let failed = AgentStatusEvent::Failed {
            task_id: "task-1".to_string(),
            error: "Error".to_string(),
        };
        assert!(reporter.report(&failed).is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_status_heartbeat_default_delivered() {
        let reporter = test_reporter(NotificationPreferences::default());
        let event = AgentStatusEvent::Heartbeat {
            status: "All systems operational".to_string(),
        };
        // With default preferences, heartbeat IS delivered (no suppression)
        assert!(reporter.report(&event).is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_event_to_message_mapping() {
        let reporter = test_reporter(NotificationPreferences::default());

        // We can't inspect the message directly, but we can verify the event type doesn't panic
        let events = vec![
            AgentStatusEvent::Working {
                task_id: "t1".to_string(),
                detail: "working".to_string(),
            },
            AgentStatusEvent::Waiting {
                task_id: "t2".to_string(),
                reason: "waiting".to_string(),
            },
            AgentStatusEvent::Completed {
                task_id: "t3".to_string(),
                summary: "done".to_string(),
            },
            AgentStatusEvent::Failed {
                task_id: "t4".to_string(),
                error: "fail".to_string(),
            },
            AgentStatusEvent::Heartbeat {
                status: "ok".to_string(),
            },
        ];

        for event in &events {
            let result = reporter.report(event);
            assert!(result.is_some(), "Default prefs should deliver all events");
            assert!(
                result.unwrap().is_ok(),
                "All events should send successfully"
            );
        }
    }
}
