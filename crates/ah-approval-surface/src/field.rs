// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which form fields are payment, identity or address fields (APR-AREQ3 of
//! `specs/Interactive-Login-Requests.md`).
//!
//! # What "marked" means
//!
//! A field is marked by what the page itself says about it, in this order of
//! authority:
//!
//! 1. its `autocomplete` attribute, the page author's own statement of what a
//!    field holds. The tokens are the HTML standard's autofill field names
//!    (<https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#autofill-field-name>):
//!    `cc-*` are payment fields; `name`, `given-name`, `family-name`, `bday*`,
//!    `sex` and the like are identity fields; `street-address`,
//!    `address-line*`, `address-level*`, `postal-code` and `country*` are
//!    address fields. The attribute may carry a section (`section-x`), a
//!    `shipping`/`billing` hint and a `webauthn` token in front of the field
//!    name; only the last field-name token matters.
//! 2. the words of its `name`, `id`, label, placeholder, `aria-label` and
//!    title, because many checkouts omit `autocomplete` (IBAN has no standard
//!    token at all) and name the field `card_number` or `iban` instead. A
//!    word list that matches the field's own words (split on anything that is
//!    not a letter or digit, and on camelCase) or, for a few long and
//!    unambiguous names, the letters of the whole spelling (`cardnumber`).
//!
//! The bias is to over-classify: a field that looks like a card number but is
//! not costs the person one typed entry; a card number typed by an agent costs
//! the guarantee. Contact details (`email`, `tel`, `url`) are not identity
//! fields: they are how an order is confirmed, not who the person is.
//!
//! When two classes match, the one that is stricter about the vault wins:
//! payment before identity before address.

use serde::{Deserialize, Serialize};

/// What the page says about one form control, read in the page by the driver.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FieldDescriptor {
    /// The selector the action named; echoed back so a listing can be acted on.
    pub selector: String,
    /// Lowercase tag: `input`, `textarea`, `select` or `contenteditable`.
    pub tag: String,
    /// The `type` of an input, lowercase (`text` when absent).
    pub input_type: String,
    /// The `name` attribute.
    pub name: String,
    /// The `id` attribute.
    pub id: String,
    /// The `autocomplete` attribute, as written.
    pub autocomplete: String,
    /// The text of the field's labels.
    pub label: String,
    /// The `placeholder` attribute.
    pub placeholder: String,
    /// The `aria-label` (and the text of `aria-labelledby`) of the field.
    pub aria_label: String,
    /// The `title` attribute.
    pub title: String,
    /// The absolute URL of the form's action, empty when the control is in no
    /// form or the form names none (it posts to the page itself).
    pub form_action: String,
}

/// The payment field a field is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentField {
    /// The card number (`cc-number`).
    CardNumber,
    /// The card's expiry as one field (`cc-exp`).
    CardExpiry,
    /// The expiry month (`cc-exp-month`).
    CardExpiryMonth,
    /// The expiry year (`cc-exp-year`).
    CardExpiryYear,
    /// The card security code (`cc-csc`).
    CardSecurityCode,
    /// The card holder's name (`cc-name`, `cc-given-name`, …).
    CardHolder,
    /// A bank account number in IBAN form.
    Iban,
    /// The bank identifier code (BIC / SWIFT).
    Bic,
    /// Any other payment field (a card type, a bank account number, a sort
    /// code): refused like the rest, and never filled, because the vault holds
    /// nothing for it.
    Other,
}

impl PaymentField {
    /// What the field is, for a message that never carries its value.
    pub fn describe(self) -> &'static str {
        match self {
            PaymentField::CardNumber => "card number",
            PaymentField::CardExpiry => "card expiry",
            PaymentField::CardExpiryMonth => "card expiry month",
            PaymentField::CardExpiryYear => "card expiry year",
            PaymentField::CardSecurityCode => "card security code",
            PaymentField::CardHolder => "card holder",
            PaymentField::Iban => "IBAN",
            PaymentField::Bic => "BIC",
            PaymentField::Other => "payment field",
        }
    }
}

/// What a field is, as far as Agent Harbor's refusal is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "class", content = "field", rename_all = "snake_case")]
pub enum FieldClass {
    /// A payment field: only Agent Harbor, from a vault payment method and
    /// under a payment grant, ever fills it.
    Payment(PaymentField),
    /// An identity field (a person's name, birth date, identity document).
    Identity,
    /// An address field.
    Address,
    /// Anything else: typing is allowed.
    Other,
}

impl FieldClass {
    /// Whether the person alone enters this field unless the vault fills it.
    pub fn is_sensitive(self) -> bool {
        !matches!(self, FieldClass::Other)
    }

    /// A short name for a message or audit entry.
    pub fn describe(self) -> String {
        match self {
            FieldClass::Payment(field) => format!("payment ({})", field.describe()),
            FieldClass::Identity => "identity".to_string(),
            FieldClass::Address => "address".to_string(),
            FieldClass::Other => "other".to_string(),
        }
    }
}

// -----------------------------------------------------------------------------
// autocomplete tokens

fn payment_from_token(token: &str) -> Option<PaymentField> {
    Some(match token {
        "cc-number" => PaymentField::CardNumber,
        "cc-exp" => PaymentField::CardExpiry,
        "cc-exp-month" => PaymentField::CardExpiryMonth,
        "cc-exp-year" => PaymentField::CardExpiryYear,
        "cc-csc" => PaymentField::CardSecurityCode,
        "cc-name" | "cc-given-name" | "cc-additional-name" | "cc-family-name" => {
            PaymentField::CardHolder
        }
        "cc-type" => PaymentField::Other,
        "transaction-amount" | "transaction-currency" => PaymentField::Other,
        _ => return None,
    })
}

const IDENTITY_TOKENS: &[&str] = &[
    "name",
    "honorific-prefix",
    "given-name",
    "additional-name",
    "family-name",
    "honorific-suffix",
    "nickname",
    "bday",
    "bday-day",
    "bday-month",
    "bday-year",
    "sex",
    "organization-title",
];

const ADDRESS_TOKENS: &[&str] = &[
    "street-address",
    "address-line1",
    "address-line2",
    "address-line3",
    "address-level1",
    "address-level2",
    "address-level3",
    "address-level4",
    "country",
    "country-name",
    "postal-code",
];

/// The last token of an `autocomplete` value that is a field name (not a
/// section, an address hint or `off`/`on`).
fn autocomplete_field(value: &str) -> Option<String> {
    value.split_whitespace().map(str::to_ascii_lowercase).rfind(|token| {
        !(token.starts_with("section-")
            || matches!(
                token.as_str(),
                "shipping"
                    | "billing"
                    | "home"
                    | "work"
                    | "mobile"
                    | "fax"
                    | "pager"
                    | "webauthn"
                    | "on"
                    | "off"
            ))
    })
}

fn classify_autocomplete(value: &str) -> Option<FieldClass> {
    let field = autocomplete_field(value)?;
    if let Some(payment) = payment_from_token(&field) {
        return Some(FieldClass::Payment(payment));
    }
    // `cc-` is the standard's payment prefix: a token it adds later is still a
    // payment field.
    if field.starts_with("cc-") {
        return Some(FieldClass::Payment(PaymentField::Other));
    }
    if IDENTITY_TOKENS.contains(&field.as_str()) {
        return Some(FieldClass::Identity);
    }
    if ADDRESS_TOKENS.contains(&field.as_str()) {
        return Some(FieldClass::Address);
    }
    None
}

// -----------------------------------------------------------------------------
// words

/// The words of `text`: lowercase runs of letters and digits, split at every
/// other character and at a lower-to-upper camelCase boundary.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut previous_lower = false;
    for c in text.chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && previous_lower && !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            previous_lower = c.is_lowercase();
            current.extend(c.to_lowercase());
        } else {
            previous_lower = false;
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Letters and digits of `text`, lowercase, with nothing between them.
fn compact(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Long names that name one kind of field wherever they appear in a spelling.
const PAYMENT_SUBSTRINGS: &[(&str, PaymentField)] = &[
    ("creditcard", PaymentField::CardNumber),
    ("debitcard", PaymentField::CardNumber),
    ("cardnumber", PaymentField::CardNumber),
    ("cardnum", PaymentField::CardNumber),
    ("ccnumber", PaymentField::CardNumber),
    ("ccnum", PaymentField::CardNumber),
    ("cardno", PaymentField::CardNumber),
    ("expirationdate", PaymentField::CardExpiry),
    ("expirydate", PaymentField::CardExpiry),
    ("expirymonth", PaymentField::CardExpiryMonth),
    ("expmonth", PaymentField::CardExpiryMonth),
    ("expiryyear", PaymentField::CardExpiryYear),
    ("expyear", PaymentField::CardExpiryYear),
    ("securitycode", PaymentField::CardSecurityCode),
    ("verificationcode", PaymentField::CardSecurityCode),
    ("cardholder", PaymentField::CardHolder),
    ("nameoncard", PaymentField::CardHolder),
    ("iban", PaymentField::Iban),
    ("swiftcode", PaymentField::Bic),
    ("routingnumber", PaymentField::Other),
    ("sortcode", PaymentField::Other),
    ("accountnumber", PaymentField::Other),
    ("bankaccount", PaymentField::Other),
];

/// Short names that count only as a whole word of the spelling.
const PAYMENT_WORDS: &[(&str, PaymentField)] = &[
    ("cvv", PaymentField::CardSecurityCode),
    ("cvv2", PaymentField::CardSecurityCode),
    ("cvc", PaymentField::CardSecurityCode),
    ("cvc2", PaymentField::CardSecurityCode),
    ("csc", PaymentField::CardSecurityCode),
    ("cid", PaymentField::CardSecurityCode),
    ("bic", PaymentField::Bic),
    ("swift", PaymentField::Bic),
    ("pan", PaymentField::CardNumber),
    ("card", PaymentField::CardNumber),
    ("cc", PaymentField::CardNumber),
    ("ccv", PaymentField::CardSecurityCode),
    ("expiry", PaymentField::CardExpiry),
    ("expiration", PaymentField::CardExpiry),
    ("exp", PaymentField::CardExpiry),
];

const IDENTITY_SUBSTRINGS: &[&str] = &[
    "firstname",
    "lastname",
    "familyname",
    "givenname",
    "fullname",
    "surname",
    "dateofbirth",
    "birthdate",
    "birthday",
    "passport",
    "nationalid",
    "idnumber",
    "identitynumber",
    "identitycard",
    "idcard",
    "taxid",
    "vatid",
    "socialsecurity",
    "driverslicense",
    "driverlicense",
    "drivinglicence",
    "drivinglicense",
];

const IDENTITY_WORDS: &[&str] = &[
    "ssn",
    "dob",
    "nin",
    "passport",
    "citizenship",
    "nationality",
];

const ADDRESS_SUBSTRINGS: &[&str] = &[
    "streetaddress",
    "addressline",
    "postalcode",
    "postcode",
    "zipcode",
    "housenumber",
    "shippingaddress",
    "billingaddress",
    "deliveryaddress",
    "stateprovince",
];

const ADDRESS_WORDS: &[&str] = &[
    "address",
    "addr",
    "street",
    "zip",
    "postcode",
    "city",
    "town",
    "province",
    "county",
    "country",
    "apartment",
    "apt",
    "suite",
];

fn text_class(texts: &[&str]) -> Option<FieldClass> {
    let spellings: Vec<(String, Vec<String>)> = texts
        .iter()
        .filter(|t| !t.trim().is_empty())
        .map(|t| (compact(t), words(t)))
        .collect();
    // Payment first: the strongest evidence of the three, and the one whose
    // refusal matters most.
    for (letters, _) in &spellings {
        if let Some((_, field)) = PAYMENT_SUBSTRINGS.iter().find(|(name, _)| letters.contains(name))
        {
            return Some(FieldClass::Payment(*field));
        }
    }
    for (_, spelling_words) in &spellings {
        if let Some((_, field)) = PAYMENT_WORDS
            .iter()
            .find(|(name, _)| spelling_words.iter().any(|word| word == name))
        {
            return Some(FieldClass::Payment(*field));
        }
    }
    for (letters, spelling_words) in &spellings {
        if IDENTITY_SUBSTRINGS.iter().any(|name| letters.contains(name))
            || IDENTITY_WORDS.iter().any(|name| spelling_words.iter().any(|w| w == name))
        {
            return Some(FieldClass::Identity);
        }
    }
    for (letters, spelling_words) in &spellings {
        if ADDRESS_SUBSTRINGS.iter().any(|name| letters.contains(name))
            || ADDRESS_WORDS.iter().any(|name| spelling_words.iter().any(|w| w == name))
        {
            return Some(FieldClass::Address);
        }
    }
    // A bare `name` word is a person's name unless a more specific word said
    // otherwise above (`username` and `filename` are one word each).
    for (_, spelling_words) in &spellings {
        if spelling_words.iter().any(|word| word == "name") {
            // `Company name`, `Search name`: only a field that is just `name`
            // or says whose name it is counts; the rest are other fields.
            let others = spelling_words.iter().filter(|w| *w != "name").count();
            if others == 0
                || spelling_words.iter().any(|w| {
                    matches!(
                        w.as_str(),
                        "first" | "last" | "full" | "your" | "my" | "legal"
                    )
                })
            {
                return Some(FieldClass::Identity);
            }
        }
    }
    None
}

/// What `field` is. The `autocomplete` attribute decides when it names a
/// field (see the module documentation); otherwise the field's own words do.
pub fn classify(field: &FieldDescriptor) -> FieldClass {
    let by_attribute = classify_autocomplete(&field.autocomplete);
    if let Some(class) = by_attribute {
        return class;
    }
    let by_text = text_class(&[
        &field.name,
        &field.id,
        &field.label,
        &field.placeholder,
        &field.aria_label,
        &field.title,
    ]);
    by_text.unwrap_or(FieldClass::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(autocomplete: &str, name: &str, label: &str) -> FieldDescriptor {
        FieldDescriptor {
            tag: "input".into(),
            input_type: "text".into(),
            autocomplete: autocomplete.into(),
            name: name.into(),
            label: label.into(),
            ..Default::default()
        }
    }

    #[test]
    fn autocomplete_tokens_mark_payment_identity_and_address_fields() {
        for (token, want) in [
            ("cc-number", FieldClass::Payment(PaymentField::CardNumber)),
            (
                "billing cc-exp",
                FieldClass::Payment(PaymentField::CardExpiry),
            ),
            (
                "section-pay cc-csc",
                FieldClass::Payment(PaymentField::CardSecurityCode),
            ),
            ("cc-name", FieldClass::Payment(PaymentField::CardHolder)),
            ("cc-future-token", FieldClass::Payment(PaymentField::Other)),
            ("given-name", FieldClass::Identity),
            ("shipping family-name", FieldClass::Identity),
            ("bday", FieldClass::Identity),
            ("street-address", FieldClass::Address),
            ("billing address-line1", FieldClass::Address),
            ("postal-code", FieldClass::Address),
            ("country", FieldClass::Address),
            ("email", FieldClass::Other),
            ("tel", FieldClass::Other),
            ("off", FieldClass::Other),
        ] {
            assert_eq!(
                classify(&field(token, "x", "")),
                want,
                "autocomplete={token}"
            );
        }
    }

    #[test]
    fn an_attribute_that_is_not_a_statement_does_not_hide_the_words() {
        // `off` and a token that names no sensitive field say nothing about
        // what the field holds, so the field's own words decide.
        let mut card = field("off", "card_number", "");
        assert_eq!(
            classify(&card),
            FieldClass::Payment(PaymentField::CardNumber)
        );
        card.autocomplete = "email".into();
        assert_eq!(
            classify(&card),
            FieldClass::Payment(PaymentField::CardNumber)
        );
        card.name = "notes".into();
        assert_eq!(classify(&card), FieldClass::Other);
        // A sensitive field-name token is a statement, whatever the words say.
        assert_eq!(
            classify(&field("street-address", "notes", "Note")),
            FieldClass::Address
        );
    }

    #[test]
    fn spellings_without_autocomplete_are_recognised() {
        for (name, label, want) in [
            (
                "card_number",
                "",
                FieldClass::Payment(PaymentField::CardNumber),
            ),
            (
                "cardNumber",
                "",
                FieldClass::Payment(PaymentField::CardNumber),
            ),
            ("ccnum", "", FieldClass::Payment(PaymentField::CardNumber)),
            ("pan", "", FieldClass::Payment(PaymentField::CardNumber)),
            (
                "field1",
                "Card number",
                FieldClass::Payment(PaymentField::CardNumber),
            ),
            (
                "cvv",
                "",
                FieldClass::Payment(PaymentField::CardSecurityCode),
            ),
            (
                "x",
                "Security code",
                FieldClass::Payment(PaymentField::CardSecurityCode),
            ),
            (
                "exp-month",
                "",
                FieldClass::Payment(PaymentField::CardExpiryMonth),
            ),
            ("iban", "", FieldClass::Payment(PaymentField::Iban)),
            ("account_iban", "", FieldClass::Payment(PaymentField::Iban)),
            ("bic", "", FieldClass::Payment(PaymentField::Bic)),
            ("swift", "", FieldClass::Payment(PaymentField::Bic)),
            (
                "holder",
                "Name on card",
                FieldClass::Payment(PaymentField::CardHolder),
            ),
            ("sortcode", "", FieldClass::Payment(PaymentField::Other)),
            ("first_name", "", FieldClass::Identity),
            ("lastName", "", FieldClass::Identity),
            ("n", "Date of birth", FieldClass::Identity),
            ("passport_no", "", FieldClass::Identity),
            ("ssn", "", FieldClass::Identity),
            ("name", "", FieldClass::Identity),
            ("street", "", FieldClass::Address),
            ("addr1", "Address line 1", FieldClass::Address),
            ("zip", "", FieldClass::Address),
            ("postcode", "", FieldClass::Address),
            ("city", "", FieldClass::Address),
            ("country", "", FieldClass::Address),
        ] {
            assert_eq!(
                classify(&field("", name, label)),
                want,
                "name={name} label={label}"
            );
        }
    }

    #[test]
    fn navigation_and_ordinary_fields_are_other() {
        for (name, label) in [
            ("q", "Search"),
            ("search", ""),
            ("username_filter", ""),
            ("filename", "Upload a file"),
            ("company_name", "Company name"),
            ("coupon", "Coupon code"),
            ("quantity", "Quantity"),
            ("notes", "Note to the seller"),
            ("email", "Email"),
            ("phone", "Phone"),
            ("discard", ""),
            ("cardigan_size", ""),
            ("expand", ""),
            ("scc", ""),
        ] {
            assert_eq!(
                classify(&field("", name, label)),
                FieldClass::Other,
                "name={name} label={label}"
            );
        }
    }

    #[test]
    fn payment_wins_over_identity_and_address() {
        // "billing address" is an address; "card holder name" is payment.
        assert_eq!(
            classify(&field("", "holder_name", "Card holder name")),
            FieldClass::Payment(PaymentField::CardHolder)
        );
        assert_eq!(
            classify(&field("", "billing_address", "")),
            FieldClass::Address
        );
    }

    #[test]
    fn words_split_on_punctuation_and_camel_case() {
        assert_eq!(words("cardNumber_1"), vec!["card", "number", "1"]);
        assert_eq!(words("CVV2"), vec!["cvv2"]);
        assert_eq!(compact("Card-Number"), "cardnumber");
    }
}
