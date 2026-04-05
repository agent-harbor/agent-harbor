// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email communication channel via SMTP using lettre.

use crate::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelStatus, CommunicationChannel,
    MessageId, Urgency,
};
use std::collections::HashMap;

/// Email channel that sends messages via SMTP.
pub struct EmailChannel {
    smtp_host: String,
    from_addr: String,
    to_addr: String,
    smtp_username: Option<String>,
    smtp_password: Option<String>,
}

impl EmailChannel {
    pub fn new(smtp_host: String, from_addr: String, to_addr: String) -> Self {
        Self {
            smtp_host,
            from_addr,
            to_addr,
            smtp_username: None,
            smtp_password: None,
        }
    }

    pub fn with_credentials(mut self, username: String, password: String) -> Self {
        self.smtp_username = Some(username);
        self.smtp_password = Some(password);
        self
    }

    pub fn from_config(config: &HashMap<String, String>) -> Result<Self, String> {
        let smtp_host = config.get("smtp_host").ok_or("Missing 'smtp_host'")?.clone();
        let from_addr = config.get("from").ok_or("Missing 'from' address")?.clone();
        let to_addr = config.get("to").ok_or("Missing 'to' address")?.clone();

        let mut channel = Self::new(smtp_host, from_addr, to_addr);
        if let (Some(user), Some(pass)) = (config.get("smtp_username"), config.get("smtp_password"))
        {
            channel = channel.with_credentials(user.clone(), pass.clone());
        }
        Ok(channel)
    }

    /// Format the email subject line from a message.
    pub fn format_subject(message: &ChannelMessage) -> String {
        let urgency_tag = match message.urgency {
            Urgency::Critical => "CRITICAL",
            Urgency::High => "HIGH",
            Urgency::Normal => "INFO",
            Urgency::Low => "LOW",
        };

        if let Some(ref title) = message.title {
            format!("[AH: {urgency_tag}] {title}")
        } else if let Some(ref category) = message.category {
            format!("[AH: {urgency_tag}] {category}")
        } else {
            format!("[AH: {urgency_tag}] Agent Harbor Notification")
        }
    }
}

impl CommunicationChannel for EmailChannel {
    fn channel_type(&self) -> &str {
        "email"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            rich_content: true,
            real_time: false,
            threading: true,
            file_attachments: true,
        }
    }

    fn status(&self) -> ChannelStatus {
        if self.smtp_host.is_empty() || self.from_addr.is_empty() || self.to_addr.is_empty() {
            ChannelStatus::Error("SMTP host, from, and to addresses must be configured".to_string())
        } else {
            ChannelStatus::Connected
        }
    }

    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        use lettre::transport::smtp::authentication::Credentials;
        use lettre::{Message, SmtpTransport, Transport};

        let subject = Self::format_subject(message);
        let msg_id = message.id.clone();

        let email = Message::builder()
            .from(
                self.from_addr
                    .parse()
                    .map_err(|e| ChannelError::ConfigError(format!("Invalid from address: {e}")))?,
            )
            .to(self
                .to_addr
                .parse()
                .map_err(|e| ChannelError::ConfigError(format!("Invalid to address: {e}")))?)
            .subject(subject)
            .body(message.content.clone())
            .map_err(|e| ChannelError::DeliveryFailed(format!("Failed to build email: {e}")))?;

        let mut transport_builder = SmtpTransport::relay(&self.smtp_host)
            .map_err(|e| ChannelError::ConfigError(format!("SMTP relay error: {e}")))?;

        if let (Some(ref user), Some(ref pass)) = (&self.smtp_username, &self.smtp_password) {
            transport_builder =
                transport_builder.credentials(Credentials::new(user.clone(), pass.clone()));
        }

        let mailer = transport_builder.build();
        mailer
            .send(&email)
            .map_err(|e| ChannelError::DeliveryFailed(format!("SMTP send error: {e}")))?;
        Ok(msg_id)
    }
}

impl std::fmt::Debug for EmailChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailChannel")
            .field("smtp_host", &self.smtp_host)
            .field("from_addr", &self.from_addr)
            .field("to_addr", &self.to_addr)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_email_subject_critical_with_title() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Server down".to_string(),
            urgency: Urgency::Critical,
            title: Some("Production Alert".to_string()),
            category: None,
            conversation: None,
        };
        assert_eq!(
            EmailChannel::format_subject(&msg),
            "[AH: CRITICAL] Production Alert"
        );
    }

    #[test]
    fn test_email_subject_normal_with_category() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Task done".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: Some("task_complete".to_string()),
            conversation: None,
        };
        assert_eq!(
            EmailChannel::format_subject(&msg),
            "[AH: INFO] task_complete"
        );
    }

    #[test]
    fn test_email_subject_no_title_or_category() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "test".to_string(),
            urgency: Urgency::Low,
            title: None,
            category: None,
            conversation: None,
        };
        assert_eq!(
            EmailChannel::format_subject(&msg),
            "[AH: LOW] Agent Harbor Notification"
        );
    }

    #[test]
    fn test_email_from_config_valid() {
        let mut config = HashMap::new();
        config.insert("smtp_host".to_string(), "smtp.example.com".to_string());
        config.insert("from".to_string(), "ah@example.com".to_string());
        config.insert("to".to_string(), "user@example.com".to_string());

        let channel = EmailChannel::from_config(&config).unwrap();
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    fn test_email_from_config_missing_host() {
        let mut config = HashMap::new();
        config.insert("from".to_string(), "ah@example.com".to_string());
        config.insert("to".to_string(), "user@example.com".to_string());

        assert!(EmailChannel::from_config(&config).is_err());
    }

    #[test]
    fn test_email_from_config_with_credentials() {
        let mut config = HashMap::new();
        config.insert("smtp_host".to_string(), "smtp.example.com".to_string());
        config.insert("from".to_string(), "ah@example.com".to_string());
        config.insert("to".to_string(), "user@example.com".to_string());
        config.insert("smtp_username".to_string(), "user".to_string());
        config.insert("smtp_password".to_string(), "pass".to_string());

        let channel = EmailChannel::from_config(&config).unwrap();
        assert!(channel.smtp_username.is_some());
        assert!(channel.smtp_password.is_some());
    }

    #[test]
    fn test_email_status_empty_config() {
        let channel = EmailChannel::new(String::new(), String::new(), String::new());
        assert!(matches!(channel.status(), ChannelStatus::Error(_)));
    }

    #[test]
    fn test_email_capabilities() {
        let channel = EmailChannel::new(
            "smtp.example.com".to_string(),
            "from@example.com".to_string(),
            "to@example.com".to_string(),
        );
        let caps = channel.capabilities();
        assert!(caps.rich_content);
        assert!(caps.threading);
        assert!(caps.file_attachments);
        assert!(!caps.real_time);
    }
}
