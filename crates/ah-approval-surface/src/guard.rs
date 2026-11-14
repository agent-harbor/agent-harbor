// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The guard in front of an approval request's surface (APR-AREQ3 and
//! APR-AREQ5 of `specs/Interactive-Login-Requests.md`).
//!
//! [`GuardedSurface`] is the only way an agent's action reaches the page. It
//! navigates, clicks and fills fields that are not payment, identity or address
//! fields; it **refuses** to put text into one that is
//! ([`SurfaceError::SensitiveField`]), and it refuses text that is itself a
//! card number or an IBAN, wherever it is asked to go
//! ([`SurfaceError::SensitiveValue`]). The one exception is
//! [`GuardedSurface::fill_payment`], which fills the *payment* fields (never
//! identity or address fields) from a vault [`PaymentMethod`], and only with a
//! [`PaymentAuthority`] that the caller built after checking the session's
//! payment grant. It types nothing the agent supplied and returns only which
//! roles it filled, never a value.
//!
//! What this is not: it does not stop a person's own typing into the surface
//! (that is the point of the surface), and it does not stop an agent that
//! reaches the browser's debugging port by another route; keeping that port
//! away from the agent is the surface host's job (it binds loopback only and
//! hands the port to nobody but the server).

use url::{Host, Url};

use crate::driver::{DriverError, PageDriver};
use crate::field::{FieldClass, FieldDescriptor, PaymentField, classify};
use crate::payment::PaymentMethod;

/// The most text one `type` action may carry.
pub const MAX_TYPED_CHARS: usize = 10_000;

/// A page form control as an agent may see it: what the page says it is and
/// how Agent Harbor classifies it. Never a value.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldView {
    /// A selector that names exactly this control.
    pub selector: String,
    /// `input`, `textarea`, `select` or `contenteditable`.
    pub tag: String,
    /// The input type.
    pub input_type: String,
    /// The `name` attribute.
    pub name: String,
    /// The label text.
    pub label: String,
    /// How Agent Harbor classifies it.
    pub class: FieldClass,
    /// Whether an agent may type into it.
    pub agent_may_type: bool,
}

/// Why a payment was not filled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PaymentRefusal {
    /// The request is not one Agent Harbor may fill a payment for (no grant
    /// covered it, the method is in another currency): the person pays.
    #[error("{0}")]
    NotCovered(String),
    /// The page is not on a secure origin (https, or a loopback host).
    #[error("the page is not on a secure origin (https)")]
    InsecureOrigin,
    /// The page is on a site the payment was not authorized for.
    #[error("the page is on '{page}', not on the payment's site '{allowed}'")]
    WrongSite {
        /// The page's host.
        page: String,
        /// The host the authority names.
        allowed: String,
    },
    /// The page has no field for the method's principal detail (the card
    /// number, the IBAN).
    #[error("the page has no {} field for this payment method", .0.describe())]
    NoPaymentField(PaymentField),
    /// A form that holds a payment field posts to another origin than the page.
    #[error("the form of '{selector}' posts to another site than the page")]
    FormPostsElsewhere {
        /// The payment field in that form.
        selector: String,
    },
}

/// Why an action was refused or failed. No message carries a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SurfaceError {
    /// Typing into a payment, identity or address field.
    #[error(
        "typing into a {} field is refused: only the person enters it, or Agent Harbor fills a payment field from the vault under a payment grant",
        .class.describe()
    )]
    SensitiveField {
        /// The selector of the field.
        selector: String,
        /// What it is.
        class: FieldClass,
    },
    /// Text that looks like a card number or an IBAN.
    #[error("text that looks like a card number or an IBAN is not typed into any field")]
    SensitiveValue {
        /// The selector it was to go to.
        selector: String,
    },
    /// More text than one action may carry.
    #[error("the text is longer than {MAX_TYPED_CHARS} characters")]
    TextTooLong,
    /// Submitting a form that holds payment, identity or address fields.
    #[error(
        "submitting a form that holds payment, identity or address fields is for the person, or for Agent Harbor after it filled the payment from the vault"
    )]
    SubmitRefused {
        /// The selector of the control.
        selector: String,
    },
    /// A URL other than http or https.
    #[error("only http and https pages can be opened: {0}")]
    UnsupportedUrl(String),
    /// A payment fill that was not allowed.
    #[error("the payment was not filled: {0}")]
    PaymentRefused(#[from] PaymentRefusal),
    /// The page could not be driven.
    #[error(transparent)]
    Driver(#[from] DriverError),
}

/// What the person must still enter after a payment fill.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillReport {
    /// The payment fields Agent Harbor filled, by role (`card number`).
    pub filled: Vec<String>,
    /// The sensitive fields it left for the person, by class (`address`,
    /// `identity`, `payment (card type)`), each once per field.
    pub left_for_person: Vec<String>,
}

/// The authority to fill payment fields, on one site. Built by the caller that
/// checked the payment grant covering the request (the REST handler); the
/// guard trusts it and checks only that the page is on the site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentAuthority {
    host: String,
}

impl PaymentAuthority {
    /// An authority for `site`: a host (`shop.example.test`), a host with a
    /// port or a URL. Only the host is kept; the fill checks the page's host
    /// against it.
    pub fn for_site(site: &str) -> Result<Self, String> {
        let trimmed = site.trim();
        let candidate = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("https://{trimmed}")
        };
        let url =
            Url::parse(&candidate).map_err(|error| format!("'{site}' is not a site: {error}"))?;
        let host = url
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| format!("'{site}' has no host"))?;
        Ok(Self {
            host: host.to_ascii_lowercase(),
        })
    }

    /// The host the payment is authorized on.
    pub fn host(&self) -> &str {
        &self.host
    }
}

/// Whether `url` is a secure origin in the sense of the W3C Secure Contexts
/// specification: https, or http on a loopback address or `localhost` name
/// (<https://w3c.github.io/webappsec-secure-contexts/#is-origin-trustworthy>).
pub fn is_secure_origin(url: &Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => match url.host() {
            Some(Host::Domain(domain)) => {
                let domain = domain.trim_end_matches('.').to_ascii_lowercase();
                domain == "localhost" || domain.ends_with(".localhost")
            }
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Whether `text` is, as a whole, a card number (12 to 19 digits, optional
/// spaces or dashes, passing the Luhn check) or an IBAN (passing the ISO 13616
/// mod-97 check).
pub fn looks_like_payment_data(text: &str) -> bool {
    let trimmed = text.trim();
    let digits: String = trimmed.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    if (12..=19).contains(&digits.len())
        && digits.chars().all(|c| c.is_ascii_digit())
        && crate::payment::luhn_valid(&digits)
    {
        return true;
    }
    iban_valid(&digits)
}

/// The ISO 13616 check: two letters, two check digits, up to 30 alphanumerics;
/// the number formed by moving the first four characters to the end and
/// spelling letters as 10 to 35 leaves 1 modulo 97.
fn iban_valid(compact: &str) -> bool {
    let compact = compact.to_ascii_uppercase();
    let bytes = compact.as_bytes();
    if !(15..=34).contains(&bytes.len())
        || !bytes[..2].iter().all(u8::is_ascii_uppercase)
        || !bytes[2..4].iter().all(u8::is_ascii_digit)
        || !bytes.iter().all(u8::is_ascii_alphanumeric)
    {
        return false;
    }
    let mut remainder = 0u32;
    for &b in bytes[4..].iter().chain(&bytes[..4]) {
        let value = if b.is_ascii_digit() {
            u32::from(b - b'0')
        } else {
            u32::from(b - b'A') + 10
        };
        remainder = if value > 9 {
            (remainder * 100 + value) % 97
        } else {
            (remainder * 10 + value) % 97
        };
    }
    remainder == 1
}

/// The guard around one page.
pub struct GuardedSurface<D: PageDriver> {
    driver: D,
}

impl<D: PageDriver> GuardedSurface<D> {
    /// Guard `driver`.
    pub fn new(driver: D) -> Self {
        Self { driver }
    }

    /// The driver, back.
    pub fn into_inner(self) -> D {
        self.driver
    }

    /// The page's address.
    pub async fn url(&mut self) -> Result<String, SurfaceError> {
        Ok(self.driver.url().await?)
    }

    /// Open `url` (http or https only).
    pub async fn navigate(&mut self, url: &str) -> Result<(), SurfaceError> {
        let parsed = crate::completion::parse_web_url(url).map_err(SurfaceError::UnsupportedUrl)?;
        Ok(self.driver.navigate(parsed.as_str()).await?)
    }

    /// The page's form controls with their classification.
    pub async fn list_fields(&mut self) -> Result<Vec<FieldView>, SurfaceError> {
        Ok(self
            .driver
            .fields()
            .await?
            .into_iter()
            .map(|field| {
                let class = classify(&field);
                FieldView {
                    selector: field.selector,
                    tag: field.tag,
                    input_type: field.input_type,
                    name: field.name,
                    label: field.label,
                    class,
                    agent_may_type: !class.is_sensitive(),
                }
            })
            .collect())
    }

    /// Click `selector`. A control that submits a form holding payment,
    /// identity or address fields is refused unless `submit_allowed` (the
    /// caller allows it only after the payment was filled from the vault under
    /// a grant): otherwise an agent could place an order the person never
    /// approved on a checkout that has the payment stored.
    pub async fn click(
        &mut self,
        selector: &str,
        submit_allowed: bool,
    ) -> Result<(), SurfaceError> {
        let target = self.driver.click_target(selector).await?;
        if target.submits_form
            && !submit_allowed
            && target.form_fields.iter().any(|field| classify(field).is_sensitive())
        {
            return Err(SurfaceError::SubmitRefused {
                selector: selector.to_string(),
            });
        }
        Ok(self.driver.click(selector).await?)
    }

    /// Put `text` into the field `selector` names, unless it is a payment,
    /// identity or address field, or the text is itself payment data.
    pub async fn type_text(&mut self, selector: &str, text: &str) -> Result<(), SurfaceError> {
        if text.chars().count() > MAX_TYPED_CHARS {
            return Err(SurfaceError::TextTooLong);
        }
        let field = self.driver.describe(selector).await?;
        let class = classify(&field);
        if class.is_sensitive() {
            return Err(SurfaceError::SensitiveField {
                selector: selector.to_string(),
                class,
            });
        }
        if looks_like_payment_data(text) {
            return Err(SurfaceError::SensitiveValue {
                selector: selector.to_string(),
            });
        }
        Ok(self.driver.set_value(selector, text, &field).await?)
    }

    /// Fill the payment fields of the page from `method`.
    ///
    /// Refused unless the page is on a secure origin and on the authority's
    /// site, has a field for the method's principal detail, and every form
    /// that holds a payment field to fill posts to the page's own origin.
    /// Nothing is entered until all of that holds. Identity and address fields
    /// are never filled; they, and payment fields the method has no value for,
    /// are reported as left for the person.
    pub async fn fill_payment(
        &mut self,
        authority: &PaymentAuthority,
        method: &PaymentMethod,
    ) -> Result<FillReport, SurfaceError> {
        let page = Url::parse(&self.driver.url().await?).map_err(|error| {
            DriverError::Protocol(format!("the page's address is not a URL: {error}"))
        })?;
        if !is_secure_origin(&page) {
            return Err(PaymentRefusal::InsecureOrigin.into());
        }
        let page_host = page.host_str().unwrap_or_default().to_ascii_lowercase();
        if page_host != authority.host {
            return Err(PaymentRefusal::WrongSite {
                page: page_host,
                allowed: authority.host.clone(),
            }
            .into());
        }

        let mut plan: Vec<(FieldDescriptor, PaymentField)> = Vec::new();
        let mut left_for_person = Vec::new();
        for field in self.driver.fields().await? {
            match classify(&field) {
                FieldClass::Payment(role)
                    if !method.candidates(role, &field.input_type).is_empty() =>
                {
                    plan.push((field, role));
                }
                class if class.is_sensitive() => left_for_person.push(class.describe()),
                _ => {}
            }
        }
        let principal = method.principal_field();
        if !plan.iter().any(|(_, role)| *role == principal) {
            return Err(PaymentRefusal::NoPaymentField(principal).into());
        }
        for (field, _) in &plan {
            if !field.form_action.is_empty() {
                let action = Url::parse(&field.form_action).map_err(|_| {
                    PaymentRefusal::FormPostsElsewhere {
                        selector: field.selector.clone(),
                    }
                })?;
                if !same_origin(&action, &page) {
                    return Err(PaymentRefusal::FormPostsElsewhere {
                        selector: field.selector.clone(),
                    }
                    .into());
                }
            }
        }

        let mut filled = Vec::new();
        for (field, role) in &plan {
            let candidates = method.candidates(*role, &field.input_type);
            if field.tag == "select" {
                // A select takes the first spelling it has an option for.
                let mut done = false;
                for value in &candidates {
                    match self.driver.set_value(&field.selector, value, field).await {
                        Ok(()) => {
                            done = true;
                            break;
                        }
                        Err(DriverError::NoSuchOption(_)) => continue,
                        Err(other) => return Err(other.into()),
                    }
                }
                if !done {
                    left_for_person.push(FieldClass::Payment(*role).describe());
                    continue;
                }
            } else {
                self.driver.set_value(&field.selector, &candidates[0], field).await?;
            }
            filled.push(role.describe().to_string());
        }
        Ok(FillReport {
            filled,
            left_for_person,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payment_looking_text_is_recognised() {
        for yes in [
            "4242424242424242",
            "4242 4242 4242 4242",
            "4242-4242-4242-4242",
            "5555555555554444",
            "DE89 3704 0044 0532 0130 00",
            "GB82WEST12345698765432",
        ] {
            assert!(looks_like_payment_data(yes), "{yes}");
        }
        for no in [
            "4242424242424241",
            "hello",
            "12345",
            "order 4242424242424242 please",
            "DE89370400440532013001",
            "",
            "1234567890123",
        ] {
            assert!(!looks_like_payment_data(no), "{no}");
        }
    }

    #[test]
    fn secure_origins_are_https_or_loopback() {
        for (url, want) in [
            ("https://shop.example.test/", true),
            ("http://shop.example.test/", false),
            ("http://127.0.0.1:8080/", true),
            ("http://[::1]:8080/", true),
            ("http://localhost:3000/", true),
            ("http://checkout.example.localhost:3000/", true),
            ("http://localhost.evil.test/", false),
            ("ftp://localhost/", false),
        ] {
            assert_eq!(is_secure_origin(&Url::parse(url).unwrap()), want, "{url}");
        }
    }

    #[test]
    fn an_authority_keeps_only_the_host() {
        for site in [
            "Shop.Example.test",
            "shop.example.test:8443",
            "https://shop.example.test/pay?x=1",
        ] {
            assert_eq!(
                PaymentAuthority::for_site(site).unwrap().host(),
                "shop.example.test",
                "{site}"
            );
        }
        assert!(PaymentAuthority::for_site("").is_err());
    }
}
