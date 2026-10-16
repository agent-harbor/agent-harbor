// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound Email **M1** verification — the agent-mailbox address model.
//!
//! Exercises `ah_credentials::inbound_address` and `email_link::InboundAddress`
//! through the public API only: minting, parsing, case-insensitive comparison,
//! the RFC 5321 local-part limit, and the configured template variants of
//! `specs/Communication-Channels.md` §"Inbound email: agent mailboxes". Pure
//! value-level logic, so no mocks, servers or filesystem are involved.

use std::collections::HashSet;

use ah_config_types::inbound_email::InboundEmailConfig;
use ah_credentials::email_link::InboundAddress;
use ah_credentials::inbound_address::{
    AddressTemplate, InboundAddressError, LOGIN_TOKEN_LEN, MAX_LOCAL_PART_LEN, Purpose, UserSlug,
};

const MAIL_DOMAIN: &str = "mail.agent-harbor.test";

fn slug(s: &str) -> UserSlug {
    UserSlug::new(s).expect("valid slug")
}

fn hosted() -> AddressTemplate {
    AddressTemplate::for_mail_domain(MAIL_DOMAIN).expect("valid mail domain")
}

fn tpl(t: &str) -> AddressTemplate {
    AddressTemplate::parse_template(t).expect("valid template")
}

fn template_err(t: &str) -> String {
    match AddressTemplate::parse_template(t) {
        Err(InboundAddressError::InvalidTemplate { reason, .. }) => reason,
        other => panic!("expected InvalidTemplate for {t:?}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Required verification: format round-trip.
// ---------------------------------------------------------------------------

#[test]
fn test_inbound_address_format_roundtrip() {
    let template = hosted();

    // A minted login address parses back to slug, purpose and token.
    let minted =
        InboundAddress::mint("claude-subscription", Some(slug("alice")), &template).expect("mint");
    let address = minted.address();
    let token = minted.token().as_str();
    assert_eq!(address, format!("alice.login-{token}@{MAIL_DOMAIN}"));
    let parsed = template.parse(address).expect("minted address parses");
    assert_eq!(parsed.slug, Some(slug("alice")));
    assert_eq!(parsed.purpose_name(), "login");
    assert_eq!(parsed.token(), Some(minted.token()));
    assert_eq!(parsed.purpose, Purpose::Login(minted.token().clone()));

    // A guessable purpose round-trips without a token.
    let manager = Purpose::named("manager").expect("manager purpose");
    let rendered = template.render(Some(&slug("alice")), &manager).expect("render");
    assert_eq!(rendered, format!("alice.manager@{MAIL_DOMAIN}"));
    let parsed = template.parse(&rendered).expect("parse");
    assert_eq!(parsed.slug, Some(slug("alice")));
    assert_eq!(parsed.purpose, manager);
    assert_eq!(parsed.token(), None);

    // Comparison is case-insensitive: an upper-cased recipient is the same
    // address, and parses to the same normalised parts.
    let shouted = address.to_ascii_uppercase();
    assert!(
        minted.matches(&shouted),
        "case-insensitive match: {shouted}"
    );
    assert_eq!(
        template.parse(&shouted).expect("upper-case parses"),
        template.parse(address).expect("lower-case parses")
    );
    assert!(!minted.matches(&format!("bob.login-{token}@{MAIL_DOMAIN}")));

    // Invalid slugs are rejected, both when minting and when parsing.
    assert_eq!(UserSlug::new(""), Err(InboundAddressError::EmptySlug));
    assert_eq!(
        UserSlug::new("al_ice"),
        Err(InboundAddressError::InvalidSlug { found: '_' })
    );
    assert_eq!(
        template.parse(&format!("al_ice.manager@{MAIL_DOMAIN}")),
        Err(InboundAddressError::InvalidSlug { found: '_' })
    );

    // Over-long local parts are rejected, both when minting and when parsing.
    // `<slug>.login-<26>` leaves 64 - 33 = 31 octets for the slug.
    let max_slug = "a".repeat(MAX_LOCAL_PART_LEN - ".login-".len() - LOGIN_TOKEN_LEN);
    let fits =
        InboundAddress::mint("acct", Some(slug(&max_slug)), &template).expect("31-char slug");
    assert_eq!(
        fits.address().split('@').next().unwrap().len(),
        MAX_LOCAL_PART_LEN
    );
    let too_long = format!("{max_slug}a");
    assert_eq!(
        InboundAddress::mint("acct", Some(slug(&too_long)), &template),
        Err(InboundAddressError::LocalPartTooLong {
            length: MAX_LOCAL_PART_LEN + 1
        })
    );
    let long_local = format!("{}.manager", "a".repeat(MAX_LOCAL_PART_LEN));
    assert_eq!(
        template.parse(&format!("{long_local}@{MAIL_DOMAIN}")),
        Err(InboundAddressError::LocalPartTooLong {
            length: long_local.len()
        })
    );
}

// ---------------------------------------------------------------------------
// Required verification: configured template variants.
// ---------------------------------------------------------------------------

#[test]
fn test_inbound_address_template_variants() {
    struct Variant {
        config: InboundEmailConfig,
        /// The local-part prefix the variant renders before `<purpose>`.
        local_prefix: &'static str,
        domain: &'static str,
        has_slug: bool,
    }
    let variants = [
        // Hosted platform: a bare mail domain.
        Variant {
            config: InboundEmailConfig {
                mail_domain: Some(MAIL_DOMAIN.to_string()),
                address_template: None,
                ..InboundEmailConfig::default()
            },
            local_prefix: "alice.",
            domain: MAIL_DOMAIN,
            has_slug: true,
        },
        // Self-hosted, with slug.
        Variant {
            config: InboundEmailConfig {
                mail_domain: None,
                address_template: Some("{slug}.{purpose}@ah.example.com".to_string()),
                ..InboundEmailConfig::default()
            },
            local_prefix: "alice.",
            domain: "ah.example.com",
            has_slug: true,
        },
        // Self-hosted single-user deployment: slug-less.
        Variant {
            config: InboundEmailConfig {
                mail_domain: None,
                address_template: Some("{purpose}@ah.example.com".to_string()),
                ..InboundEmailConfig::default()
            },
            local_prefix: "",
            domain: "ah.example.com",
            has_slug: false,
        },
        // Plus-addressing on an existing mailbox.
        Variant {
            config: InboundEmailConfig {
                mail_domain: None,
                address_template: Some("agents+{slug}.{purpose}@example.com".to_string()),
                ..InboundEmailConfig::default()
            },
            local_prefix: "agents+alice.",
            domain: "example.com",
            has_slug: true,
        },
        // Plus-addressing, slug-less.
        Variant {
            config: InboundEmailConfig {
                mail_domain: None,
                address_template: Some("agents+{purpose}@example.com".to_string()),
                ..InboundEmailConfig::default()
            },
            local_prefix: "agents+",
            domain: "example.com",
            has_slug: false,
        },
    ];

    for v in &variants {
        let template = AddressTemplate::from_config(&v.config)
            .expect("valid configuration")
            .expect("configured");
        assert_eq!(template.domain(), v.domain);
        assert_eq!(template.has_slug(), v.has_slug);
        let expected_slug = v.has_slug.then(|| slug("alice"));

        // Guessable purpose.
        let manager = Purpose::named("manager").unwrap();
        let rendered = template.render(Some(&slug("alice")), &manager).expect("render manager");
        assert_eq!(rendered, format!("{}manager@{}", v.local_prefix, v.domain));
        let parsed = template.parse(&rendered).expect("parse manager");
        assert_eq!(parsed.slug, expected_slug, "{rendered}");
        assert_eq!(parsed.purpose, manager);

        // Credential-bearing purpose, minted through InboundAddress.
        let minted = InboundAddress::mint("acct", Some(slug("alice")), &template).expect("mint");
        let token = minted.token().as_str();
        assert_eq!(
            minted.address(),
            format!("{}login-{token}@{}", v.local_prefix, v.domain)
        );
        assert_eq!(minted.slug().cloned(), expected_slug);
        let parsed = template.parse(&minted.address().to_ascii_uppercase()).expect("parse login");
        assert_eq!(parsed.slug, expected_slug);
        assert_eq!(parsed.token(), Some(minted.token()));
        assert!(minted.matches(minted.address()));

        // The template's configuration form re-parses to the same template.
        assert_eq!(tpl(&template.to_string()), template);

        // An address under another variant's shape does not parse here.
        assert!(template.parse(&format!("{}manager@other.example", v.local_prefix)).is_err());
    }

    // A plus-addressing template refuses a recipient without its mailbox prefix.
    let plus = tpl("agents+{slug}.{purpose}@example.com");
    assert_eq!(
        plus.parse("alice.manager@example.com"),
        Err(InboundAddressError::PrefixMismatch {
            expected: "agents+".to_string()
        })
    );
    // A slug-less template reads a dotted local part as a (rejected) purpose
    // rather than guessing at a slug.
    let slugless = tpl("{purpose}@ah.example.com");
    assert_eq!(
        slugless.parse("alice.manager@ah.example.com"),
        Err(InboundAddressError::InvalidPurpose { found: '.' })
    );

    // Configuration: neither key means no inbound mailboxes; both is ambiguous.
    assert_eq!(
        AddressTemplate::from_config(&InboundEmailConfig::default()),
        Ok(None)
    );
    assert_eq!(
        AddressTemplate::from_config(&InboundEmailConfig {
            mail_domain: Some(MAIL_DOMAIN.to_string()),
            address_template: Some("{purpose}@ah.example.com".to_string()),
            ..InboundEmailConfig::default()
        }),
        Err(InboundAddressError::ConflictingConfig)
    );
}

// ---------------------------------------------------------------------------
// Edge cases.
// ---------------------------------------------------------------------------

#[test]
fn test_inbound_address_uppercase_input_is_normalised() {
    assert_eq!(slug("Alice-01").as_str(), "alice-01");
    assert_eq!(Purpose::named("MANAGER").unwrap().name(), "manager");
    let t = tpl("Agents+{slug}.{purpose}@AH.Example.COM");
    assert_eq!(t.to_string(), "agents+{slug}.{purpose}@ah.example.com");
    let parsed = t.parse("AGENTS+ALICE.MANAGER@ah.EXAMPLE.com").expect("parse");
    assert_eq!(parsed.slug, Some(slug("alice")));
    assert_eq!(parsed.purpose_name(), "manager");
}

#[test]
fn test_inbound_address_rejects_bad_slugs() {
    let t = hosted();
    for (bad, found) in [
        ("a.b", '.'),
        ("a_b", '_'),
        ("a+b", '+'),
        ("a b", ' '),
        ("ä", 'ä'),
    ] {
        assert_eq!(
            UserSlug::new(bad),
            Err(InboundAddressError::InvalidSlug { found }),
            "{bad:?}"
        );
    }
    assert_eq!(
        t.parse(&format!(".manager@{MAIL_DOMAIN}")),
        Err(InboundAddressError::EmptySlug)
    );
    assert_eq!(
        t.parse(&format!("a+b.manager@{MAIL_DOMAIN}")),
        Err(InboundAddressError::InvalidSlug { found: '+' })
    );
    // With a slug slot the first '.' always separates slug and purpose, so a
    // second '.' lands in the purpose and is rejected there.
    assert_eq!(
        t.parse(&format!("alice.bob.manager@{MAIL_DOMAIN}")),
        Err(InboundAddressError::InvalidPurpose { found: '.' })
    );
    assert_eq!(
        t.parse(&format!("alicemanager@{MAIL_DOMAIN}")),
        Err(InboundAddressError::MissingSeparator)
    );
}

#[test]
fn test_inbound_address_rejects_bad_addresses() {
    let t = hosted();
    assert_eq!(
        t.parse("alice.manager"),
        Err(InboundAddressError::MissingAt)
    );
    assert_eq!(
        t.parse("alice.manager@example.com"),
        Err(InboundAddressError::DomainMismatch {
            expected: MAIL_DOMAIN.to_string(),
            found: "example.com".to_string()
        })
    );
    assert_eq!(
        t.parse(&format!("alice.@{MAIL_DOMAIN}")),
        Err(InboundAddressError::EmptyPurpose)
    );
    assert_eq!(
        t.render(None, &Purpose::named("manager").unwrap()),
        Err(InboundAddressError::MissingSlug)
    );
    assert_eq!(
        InboundAddress::mint("acct", None, &t),
        Err(InboundAddressError::MissingSlug)
    );
}

#[test]
fn test_inbound_address_login_purpose_requires_a_valid_token() {
    let t = hosted();
    let invalid = Err(InboundAddressError::InvalidToken {
        purpose: "login".to_string(),
    });
    // No token, an empty token, a short one, one with characters outside the
    // base32hex alphabet, and one with non-canonical trailing bits.
    for local in [
        "alice.login".to_string(),
        "alice.login-".to_string(),
        "alice.login-deadbeef".to_string(),
        format!("alice.login-{}", "w".repeat(LOGIN_TOKEN_LEN)),
        format!("alice.login-{}", "1".repeat(LOGIN_TOKEN_LEN)),
    ] {
        assert_eq!(
            t.parse(&format!("{local}@{MAIL_DOMAIN}")),
            invalid,
            "{local}"
        );
    }
    // A credential purpose cannot be minted as a guessable one.
    for reserved in ["login", "login-abc", "LOGIN"] {
        assert!(
            matches!(
                Purpose::named(reserved),
                Err(InboundAddressError::ReservedPurpose { .. })
            ),
            "{reserved}"
        );
    }
    // Names that merely start with the letters "login" are ordinary purposes.
    assert_eq!(Purpose::named("logins").unwrap().name(), "logins");
}

#[test]
fn test_inbound_address_token_entropy_and_length() {
    let t = hosted();
    let first = InboundAddress::mint("acct", Some(slug("alice")), &t).unwrap();
    let mut seen = HashSet::new();
    let mut current = first.clone();
    for _ in 0..256 {
        let token = current.token().as_str().to_string();
        assert_eq!(token.len(), LOGIN_TOKEN_LEN);
        assert!(
            token.chars().all(|c| matches!(c, '0'..='9' | 'a'..='v')),
            "lowercase base32hex: {token}"
        );
        assert!(seen.insert(token), "tokens never repeat");
        current = current.rotate().expect("rotate");
        assert_eq!(current.account(), first.account());
        assert_eq!(current.slug(), first.slug());
    }
    // 256 tokens of 26 base32 characters: a CSPRNG uses (nearly) the whole
    // 32-symbol alphabet; a constant or low-entropy generator would not.
    let symbols: HashSet<char> = seen.iter().flat_map(|t| t.chars()).collect();
    assert!(
        symbols.len() >= 30,
        "only {} distinct symbols",
        symbols.len()
    );
}

#[test]
fn test_inbound_address_template_errors() {
    assert!(
        template_err("{slug}.{purpose}{domain}@example.com")
            .contains("unknown placeholder {domain}")
    );
    assert!(template_err("{user}.{purpose}@example.com").contains("unknown placeholder {user}"));
    assert!(template_err("{slug}@example.com").contains("missing the {purpose}"));
    assert!(template_err("agents@example.com").contains("missing the {purpose}"));
    assert!(template_err("{purpose}.{slug}@example.com").contains("must end the local part"));
    assert!(template_err("{purpose}-x@example.com").contains("must end the local part"));
    assert!(template_err("{purpose}.{purpose}@example.com").contains("more than once"));
    assert!(template_err("{slug}.{slug}.{purpose}@example.com").contains("more than once"));
    assert!(template_err("{slug}{purpose}@example.com").contains("followed directly by '.'"));
    assert!(template_err("{slug}-{purpose}@example.com").contains("followed directly by '.'"));
    assert!(template_err("agents{purpose}@example.com").contains("plus-addressing"));
    assert!(template_err("a+b+{purpose}@example.com").contains("plus-addressing"));
    assert!(template_err("{purpose}").contains("missing '@'"));
    assert!(template_err("a@{purpose}@example.com").contains("more than one '@'"));
    assert!(
        template_err("{purpose}@{slug}.example.com").contains("not allowed in the mail domain")
    );
    assert!(template_err("{purpose@example.com").contains("unclosed"));
    assert!(template_err("purpose}@example.com").contains("unmatched"));
    assert!(matches!(
        AddressTemplate::parse_template("{purpose}@exa_mple.com"),
        Err(InboundAddressError::InvalidDomain { .. })
    ));
    assert!(matches!(
        AddressTemplate::for_mail_domain(""),
        Err(InboundAddressError::InvalidDomain { .. })
    ));
}

#[test]
fn test_inbound_address_from_resolved_config() {
    let resolved = serde_json::json!({
        "inbound-email": { "address-template": "agents+{slug}.{purpose}@example.com" }
    });
    let t = AddressTemplate::from_resolved_config(&resolved).unwrap().expect("configured");
    assert_eq!(t.mailbox_prefix(), "agents+");
    assert_eq!(
        AddressTemplate::from_resolved_config(&serde_json::json!({})).unwrap(),
        None
    );
    assert_eq!(
        AddressTemplate::from_resolved_config(&serde_json::json!({ "inbound-email": null }))
            .unwrap(),
        None
    );
    let misspelled = serde_json::json!({ "inbound-email": { "domain": "x.example" } });
    assert!(matches!(
        AddressTemplate::from_resolved_config(&misspelled),
        Err(ah_credentials::Error::Config(_))
    ));
    let both = serde_json::json!({
        "inbound-email": { "mail-domain": "x.example", "address-template": "{purpose}@x.example" }
    });
    assert!(matches!(
        AddressTemplate::from_resolved_config(&both),
        Err(ah_credentials::Error::Config(_))
    ));
}
