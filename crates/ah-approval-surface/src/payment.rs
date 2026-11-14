// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The payment method Agent Harbor fills from the vault (APR-AREQ5 of
//! `specs/Interactive-Login-Requests.md`).
//!
//! A payment method is a card (preferably a virtual card with its own limits
//! at the issuer) or a bank-transfer template. It lives in the vault
//! (`ah_vault::Vault::seal_payment_method`) and is read only by Agent Harbor
//! when it fills a checkout. The agent names a method by its **id**, which is
//! not secret; the details are never part of a value that is serialized to a
//! response, a message, an audit entry or a log: [`PaymentMethod`] implements
//! `Debug` without them and holds them in zeroizing strings, and the only way
//! to get them out is [`PaymentMethod::candidates`], whose caller is the fill.

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::field::PaymentField;

/// The longest id a payment method may have.
pub const MAX_METHOD_ID_CHARS: usize = 64;

/// Whether `id` is a valid payment method id: 1 to 64 ASCII letters, digits,
/// `-`, `_` or `.`, not starting with a dot. The id becomes part of a vault
/// object's file name, so nothing else is allowed.
pub fn valid_method_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_METHOD_ID_CHARS
        && !id.starts_with('.')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The secret details of a payment method.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaymentDetails {
    /// A card.
    #[serde(rename_all = "camelCase")]
    Card {
        /// The card number (PAN), digits with optional spaces.
        number: Zeroizing<String>,
        /// The expiry month, `1` to `12`.
        exp_month: u8,
        /// The expiry year, four digits.
        exp_year: u16,
        /// The security code.
        #[serde(default)]
        security_code: Option<Zeroizing<String>>,
        /// The name on the card.
        #[serde(default)]
        holder: Option<Zeroizing<String>>,
    },
    /// A bank-transfer template.
    #[serde(rename_all = "camelCase")]
    BankTransfer {
        /// The IBAN to pay from, or to, as the checkout asks.
        iban: Zeroizing<String>,
        /// The BIC.
        #[serde(default)]
        bic: Option<Zeroizing<String>>,
    },
}

/// A payment method as the vault keeps it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentMethod {
    /// The id the agent names it by.
    pub id: String,
    /// A label for a person to recognise it (never a number).
    pub label: String,
    /// The currency it pays in (ISO 4217), when it is limited to one.
    #[serde(default)]
    pub currency: Option<String>,
    /// The secret details.
    pub details: PaymentDetails,
}

/// What may be said about a payment method without its details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentMethodSummary {
    /// The id.
    pub id: String,
    /// The label.
    pub label: String,
    /// The currency.
    pub currency: Option<String>,
    /// `card` or `bank_transfer`.
    pub kind: String,
}

impl std::fmt::Debug for PaymentMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaymentMethod")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("currency", &self.currency)
            .field("details", &"<redacted>")
            .finish()
    }
}

impl PaymentMethod {
    /// The method without its details.
    pub fn summary(&self) -> PaymentMethodSummary {
        PaymentMethodSummary {
            id: self.id.clone(),
            label: self.label.clone(),
            currency: self.currency.clone(),
            kind: match self.details {
                PaymentDetails::Card { .. } => "card",
                PaymentDetails::BankTransfer { .. } => "bank_transfer",
            }
            .to_string(),
        }
    }

    /// Whether the method is well formed: a valid id, a card with 12 to 19
    /// digits that pass the Luhn check and a month and year in range, or an
    /// IBAN-shaped string.
    pub fn validate(&self) -> Result<(), String> {
        if !valid_method_id(&self.id) {
            return Err(format!(
                "'{}' is not a valid payment method id (1-64 letters, digits, '-', '_', '.')",
                self.id
            ));
        }
        match &self.details {
            PaymentDetails::Card {
                number,
                exp_month,
                exp_year,
                security_code,
                ..
            } => {
                let digits: String = number.chars().filter(|c| !c.is_whitespace()).collect();
                if !(12..=19).contains(&digits.len())
                    || !digits.chars().all(|c| c.is_ascii_digit())
                    || !luhn_valid(&digits)
                {
                    return Err("the card number is not a valid card number".to_string());
                }
                if !(1..=12).contains(exp_month) {
                    return Err("the expiry month must be 1 to 12".to_string());
                }
                if !(2000..=2999).contains(exp_year) {
                    return Err("the expiry year must have four digits".to_string());
                }
                if let Some(code) = security_code {
                    if !(3..=4).contains(&code.len()) || !code.chars().all(|c| c.is_ascii_digit()) {
                        return Err("the security code must be 3 or 4 digits".to_string());
                    }
                }
            }
            PaymentDetails::BankTransfer { iban, .. } => {
                let compact: String = iban.chars().filter(|c| !c.is_whitespace()).collect();
                if !(15..=34).contains(&compact.len())
                    || !compact.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    return Err("the IBAN is not IBAN-shaped".to_string());
                }
            }
        }
        Ok(())
    }

    /// The values this method has for `field`, best first. An `<input>` is
    /// typed the first; a `<select>` takes the first of them it has an option
    /// for. Empty when the method has nothing for the field (a card has no
    /// IBAN, a field with no standard value such as a card type).
    ///
    /// This is the one place the details leave the method, and its only
    /// caller is the fill ([`crate::guard::GuardedSurface::fill_payment`]).
    pub fn candidates(&self, field: PaymentField, input_type: &str) -> Vec<Zeroizing<String>> {
        let one = |value: String| vec![Zeroizing::new(value)];
        match (&self.details, field) {
            (PaymentDetails::Card { number, .. }, PaymentField::CardNumber) => {
                one(number.chars().filter(|c| !c.is_whitespace()).collect())
            }
            (
                PaymentDetails::Card {
                    exp_month,
                    exp_year,
                    ..
                },
                PaymentField::CardExpiry,
            ) => {
                if input_type == "month" {
                    one(format!("{exp_year:04}-{exp_month:02}"))
                } else {
                    vec![
                        Zeroizing::new(format!("{exp_month:02}/{:02}", exp_year % 100)),
                        Zeroizing::new(format!("{exp_month:02}/{exp_year:04}")),
                        Zeroizing::new(format!("{exp_month:02}{:02}", exp_year % 100)),
                    ]
                }
            }
            (PaymentDetails::Card { exp_month, .. }, PaymentField::CardExpiryMonth) => vec![
                Zeroizing::new(format!("{exp_month:02}")),
                Zeroizing::new(exp_month.to_string()),
            ],
            (PaymentDetails::Card { exp_year, .. }, PaymentField::CardExpiryYear) => vec![
                Zeroizing::new(format!("{exp_year:04}")),
                Zeroizing::new(format!("{:02}", exp_year % 100)),
            ],
            (
                PaymentDetails::Card {
                    security_code: Some(code),
                    ..
                },
                PaymentField::CardSecurityCode,
            ) => one(code.to_string()),
            (
                PaymentDetails::Card {
                    holder: Some(holder),
                    ..
                },
                PaymentField::CardHolder,
            ) => one(holder.to_string()),
            (PaymentDetails::BankTransfer { iban, .. }, PaymentField::Iban) => {
                one(iban.chars().filter(|c| !c.is_whitespace()).collect())
            }
            (PaymentDetails::BankTransfer { bic: Some(bic), .. }, PaymentField::Bic) => {
                one(bic.to_string())
            }
            _ => Vec::new(),
        }
    }

    /// The role that identifies the payment on a page: the card number or the
    /// IBAN. A page without a field for it has no payment form this method can
    /// pay.
    pub fn principal_field(&self) -> PaymentField {
        match self.details {
            PaymentDetails::Card { .. } => PaymentField::CardNumber,
            PaymentDetails::BankTransfer { .. } => PaymentField::Iban,
        }
    }
}

/// The Luhn checksum (ISO/IEC 7812-1, annex B) of a digit string.
pub fn luhn_valid(digits: &str) -> bool {
    let mut sum = 0u32;
    for (index, c) in digits.chars().rev().enumerate() {
        let Some(mut digit) = c.to_digit(10) else {
            return false;
        };
        if index % 2 == 1 {
            digit *= 2;
            if digit > 9 {
                digit -= 9;
            }
        }
        sum += digit;
    }
    sum.is_multiple_of(10) && !digits.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> PaymentMethod {
        PaymentMethod {
            id: "virtual-1".into(),
            label: "virtual card".into(),
            currency: Some("USD".into()),
            details: PaymentDetails::Card {
                number: Zeroizing::new("4242 4242 4242 4242".into()),
                exp_month: 6,
                exp_year: 2031,
                security_code: Some(Zeroizing::new("737".into())),
                holder: Some(Zeroizing::new("Pat Example".into())),
            },
        }
    }

    #[test]
    fn debug_and_summary_never_carry_the_details() {
        let method = card();
        let shown = format!("{method:?} {:?}", method.summary());
        for secret in ["4242", "737", "Pat Example", "2031"] {
            assert!(!shown.contains(secret), "{shown} leaks {secret}");
        }
        assert!(shown.contains("virtual-1"));
    }

    #[test]
    fn a_card_validates_and_a_bad_one_does_not() {
        assert!(card().validate().is_ok());
        let mut bad = card();
        if let PaymentDetails::Card { number, .. } = &mut bad.details {
            *number = Zeroizing::new("4242 4242 4242 4243".into());
        }
        assert!(bad.validate().is_err(), "a failed Luhn check is refused");
        bad.id = "../etc".into();
        assert!(bad.validate().unwrap_err().contains("not a valid payment method id"));
    }

    #[test]
    fn candidates_cover_inputs_and_selects_and_stay_empty_for_what_is_not_held() {
        let method = card();
        let values = |field, kind| -> Vec<String> {
            method.candidates(field, kind).iter().map(|v| v.to_string()).collect()
        };
        assert_eq!(
            values(PaymentField::CardNumber, "text"),
            ["4242424242424242"]
        );
        assert_eq!(values(PaymentField::CardExpiry, "month"), ["2031-06"]);
        assert_eq!(values(PaymentField::CardExpiry, "text")[0], "06/31");
        assert_eq!(values(PaymentField::CardExpiryMonth, "text"), ["06", "6"]);
        assert_eq!(values(PaymentField::CardExpiryYear, "text"), ["2031", "31"]);
        assert_eq!(values(PaymentField::CardSecurityCode, "text"), ["737"]);
        assert!(values(PaymentField::Iban, "text").is_empty());
        assert!(values(PaymentField::Other, "text").is_empty());
    }

    #[test]
    fn a_method_round_trips_through_json() {
        let text = serde_json::to_string(&card()).unwrap();
        let back: PaymentMethod = serde_json::from_str(&text).unwrap();
        assert_eq!(back.id, "virtual-1");
        assert!(back.validate().is_ok());
    }

    #[test]
    fn luhn_accepts_the_public_test_numbers_only() {
        assert!(luhn_valid("4242424242424242"));
        assert!(luhn_valid("5555555555554444"));
        assert!(!luhn_valid("4242424242424241"));
        assert!(!luhn_valid(""));
        assert!(!luhn_valid("42a2"));
    }

    #[test]
    fn method_ids_are_one_safe_component() {
        for ok in ["virtual-1", "A_b.c", "x"] {
            assert!(valid_method_id(ok), "{ok}");
        }
        for bad in ["", ".hidden", "a/b", "a b", "../x", &"x".repeat(65)] {
            assert!(!valid_method_id(bad), "{bad}");
        }
    }
}
