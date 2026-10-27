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
    use_tls: bool,
    smtp_port: Option<u16>,
}

impl EmailChannel {
    pub fn new(smtp_host: String, from_addr: String, to_addr: String) -> Self {
        Self {
            smtp_host,
            from_addr,
            to_addr,
            smtp_username: None,
            smtp_password: None,
            use_tls: true,
            smtp_port: None,
        }
    }

    pub fn with_credentials(mut self, username: String, password: String) -> Self {
        self.smtp_username = Some(username);
        self.smtp_password = Some(password);
        self
    }

    /// Set whether to use TLS for the SMTP connection.
    /// When false, uses `SmtpTransport::builder_dangerous()` (plain TCP).
    pub fn with_tls(mut self, use_tls: bool) -> Self {
        self.use_tls = use_tls;
        self
    }

    /// Set the SMTP port explicitly.
    pub fn with_smtp_port(mut self, port: u16) -> Self {
        self.smtp_port = Some(port);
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
        if let Some(tls_str) = config.get("tls") {
            let use_tls = tls_str.to_lowercase() != "false";
            channel = channel.with_tls(use_tls);
        }
        if let Some(port_str) = config.get("smtp_port") {
            if let Ok(port) = port_str.parse::<u16>() {
                channel = channel.with_smtp_port(port);
            }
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
            // Mail clients render HTML and attachments but run no scripts and
            // offer no drawing surface; replies are not bound to feedback.
            annotation: false,
            interactive_html: false,
            variant_comparison: false,
            inline_reply: false,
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

        let mailer = if self.use_tls {
            let mut builder = SmtpTransport::relay(&self.smtp_host)
                .map_err(|e| ChannelError::ConfigError(format!("SMTP relay error: {e}")))?;
            if let Some(port) = self.smtp_port {
                builder = builder.port(port);
            }
            if let (Some(ref user), Some(ref pass)) = (&self.smtp_username, &self.smtp_password) {
                builder = builder.credentials(Credentials::new(user.clone(), pass.clone()));
            }
            builder.build()
        } else {
            let mut builder = SmtpTransport::builder_dangerous(&self.smtp_host);
            if let Some(port) = self.smtp_port {
                builder = builder.port(port);
            }
            if let (Some(ref user), Some(ref pass)) = (&self.smtp_username, &self.smtp_password) {
                builder = builder.credentials(Credentials::new(user.clone(), pass.clone()));
            }
            builder.build()
        };
        mailer.send(&email).map_err(smtp_error_to_channel_error)?;
        Ok(msg_id)
    }
}

/// Map an SMTP failure onto the channel error vocabulary: a 4xx reply
/// ("transient negative completion", RFC 5321 §4.2.1,
/// <https://www.rfc-editor.org/rfc/rfc5321#section-4.2.1>), a connection or
/// network failure and a timeout may succeed later; a 5xx reply ("permanent
/// negative completion"), a malformed response and a client-side error repeat.
fn smtp_error_to_channel_error(error: lettre::transport::smtp::Error) -> ChannelError {
    let message = format!("SMTP send error: {error}");
    if error.is_permanent() || error.is_client() || error.is_response() {
        ChannelError::DeliveryFailed(message)
    } else {
        ChannelError::Unavailable(message)
    }
}

impl std::fmt::Debug for EmailChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailChannel")
            .field("smtp_host", &self.smtp_host)
            .field("from_addr", &self.from_addr)
            .field("to_addr", &self.to_addr)
            .field("use_tls", &self.use_tls)
            .field("smtp_port", &self.smtp_port)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_email_from_config_valid() {
        let mut config = HashMap::new();
        config.insert("smtp_host".to_string(), "smtp.example.com".to_string());
        config.insert("from".to_string(), "ah@example.com".to_string());
        config.insert("to".to_string(), "user@example.com".to_string());

        let channel = EmailChannel::from_config(&config).unwrap();
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_email_from_config_missing_host() {
        let mut config = HashMap::new();
        config.insert("from".to_string(), "ah@example.com".to_string());
        config.insert("to".to_string(), "user@example.com".to_string());

        assert!(EmailChannel::from_config(&config).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_email_status_empty_config() {
        let channel = EmailChannel::new(String::new(), String::new(), String::new());
        assert!(matches!(channel.status(), ChannelStatus::Error(_)));
    }

    #[test]
    #[serial_test::parallel(env)]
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

    #[test]
    #[serial_test::parallel(env)]
    fn test_email_tls_defaults_to_true() {
        let channel = EmailChannel::new(
            "smtp.example.com".to_string(),
            "from@example.com".to_string(),
            "to@example.com".to_string(),
        );
        assert!(channel.use_tls);
        assert!(channel.smtp_port.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_email_with_tls_false() {
        let channel = EmailChannel::new(
            "localhost".to_string(),
            "from@test.local".to_string(),
            "to@test.local".to_string(),
        )
        .with_tls(false)
        .with_smtp_port(1025);

        assert!(!channel.use_tls);
        assert_eq!(channel.smtp_port, Some(1025));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_email_from_config_with_tls_and_port() {
        let mut config = HashMap::new();
        config.insert("smtp_host".to_string(), "localhost".to_string());
        config.insert("from".to_string(), "ah@test.local".to_string());
        config.insert("to".to_string(), "user@test.local".to_string());
        config.insert("tls".to_string(), "false".to_string());
        config.insert("smtp_port".to_string(), "1025".to_string());

        let channel = EmailChannel::from_config(&config).unwrap();
        assert!(!channel.use_tls);
        assert_eq!(channel.smtp_port, Some(1025));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_email_from_config_tls_defaults_true() {
        let mut config = HashMap::new();
        config.insert("smtp_host".to_string(), "smtp.example.com".to_string());
        config.insert("from".to_string(), "ah@example.com".to_string());
        config.insert("to".to_string(), "user@example.com".to_string());

        let channel = EmailChannel::from_config(&config).unwrap();
        assert!(channel.use_tls);
    }
}

// E2E tests that require an external SMTP server (Mailpit).
// Run Mailpit: docker run -p 1025:1025 -p 8025:8025 axllent/mailpit
#[cfg(test)]
mod e2e_tests {
    use super::*;
    use crate::communication::{ChannelMessage, CommunicationChannel, MessageId, Urgency};

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    #[ignore = "requires Mailpit: docker run -p 1025:1025 -p 8025:8025 axllent/mailpit"]
    async fn test_email_send_e2e_mailpit() {
        // Clear Mailpit inbox
        let http = reqwest::Client::new();
        let _ = http.delete("http://localhost:8025/api/v1/messages").send().await;

        // Send email via EmailChannel with TLS disabled (Mailpit uses plain SMTP)
        let channel = EmailChannel::new(
            "localhost".to_string(),
            "agent@test.local".to_string(),
            "user@test.local".to_string(),
        )
        .with_tls(false)
        .with_smtp_port(1025);

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Build failed on main branch".to_string(),
            urgency: Urgency::High,
            title: Some("CI Alert".to_string()),
            category: Some("task_failed".to_string()),
            conversation: None,
        };

        channel.send(&msg).unwrap();

        // Give Mailpit a moment to process the email
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        // Query Mailpit API to verify the email was received
        let resp: serde_json::Value = http
            .get("http://localhost:8025/api/v1/messages")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let messages = resp["messages"].as_array().expect("messages should be array");
        assert!(
            !messages.is_empty(),
            "Mailpit should have received the email"
        );

        let email = &messages[0];
        let subject = email["Subject"].as_str().unwrap();
        assert!(
            subject.contains("[AH: HIGH]"),
            "Subject should contain urgency: {subject}"
        );
        assert!(
            subject.contains("CI Alert"),
            "Subject should contain title: {subject}"
        );
    }
}
