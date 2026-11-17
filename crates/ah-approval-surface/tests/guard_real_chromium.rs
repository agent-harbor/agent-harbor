// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The guard of an approval request's surface (APR-AREQ3, APR-AREQ5 of
//! `specs/Interactive-Login-Requests.md`; milestone AQ4) against a real
//! Chromium, driven over the DevTools Protocol, on a synthetic checkout page
//! served from loopback (`ah_approval_surface::testkit`). No real site is
//! contacted. Card numbers are public test numbers.
//!
//! The named acceptance tests of the milestone are in
//! `crates/ah-rest-server/tests/approval_surfaces.rs`, which drives the same
//! guard through the REST handlers; these cover the guard's own rules.
//!
//! A missing Chromium fails the test with the instruction to set
//! `AH_TEST_CHROMIUM`: the guard has nothing to guard without a page, and a
//! skip would read as a pass.

#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_approval_surface::testkit::{
    Browser, FixtureShop, SHOP_HOST, START_PAGE_WAIT, wait_for_start_page,
};
use ah_approval_surface::{
    CdpPageDriver, DriverError, FieldClass, GuardedSurface, PageDriver, PaymentAuthority,
    PaymentDetails, PaymentMethod, PaymentRefusal, SurfaceError,
};
use zeroize::Zeroizing;

const CARD: &str = "4242424242424242";

fn card() -> PaymentMethod {
    PaymentMethod {
        id: "virtual-1".into(),
        label: "virtual card".into(),
        currency: Some("USD".into()),
        details: PaymentDetails::Card {
            number: Zeroizing::new(CARD.into()),
            exp_month: 6,
            exp_year: 2031,
            security_code: Some(Zeroizing::new("737".into())),
            holder: Some(Zeroizing::new("Pat Example".into())),
        },
    }
}

struct Page {
    _shop: FixtureShop,
    _browser: Browser,
    guard: GuardedSurface<CdpPageDriver>,
    peek: CdpPageDriver,
}

async fn open(path: &str, extra: &[&str]) -> Page {
    let shop = FixtureShop::start();
    let browser = Browser::launch(&shop.url(path), extra).expect("launch Chromium");
    let mut driver = browser.driver().await.expect("attach to the page");
    // The start page is loading: wait until it is the shop's page.
    let port = format!(":{}", shop_port(&shop));
    wait_for_start_page(&mut driver, &port, &shop, START_PAGE_WAIT)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    // The test's own view of the page, over the same pipe.
    let peek = driver.clone();
    Page {
        _shop: shop,
        _browser: browser,
        guard: GuardedSurface::new(driver),
        peek,
    }
}

fn shop_port(shop: &FixtureShop) -> u16 {
    shop.url("/").rsplit(':').next().unwrap().trim_end_matches('/').parse().unwrap()
}

#[tokio::test]
async fn sensitive_fields_are_refused_and_other_fields_work() {
    let mut page = open("/checkout", &[]).await;
    for (selector, class) in [
        ("#cc", "payment"),
        ("#cvc", "payment"),
        ("#holder", "payment"),
        ("#iban", "payment"),
        ("#exp-m", "payment"),
        ("#given", "identity"),
        ("#street", "address"),
        ("#postal", "address"),
        ("#country", "address"),
    ] {
        let error = page.guard.type_text(selector, "Pat Example").await.unwrap_err();
        match error {
            SurfaceError::SensitiveField {
                selector: s,
                class: c,
            } => {
                assert_eq!(s, selector);
                assert!(c.describe().starts_with(class), "{selector}: {c:?}");
            }
            other => panic!("{selector}: {other:?}"),
        }
        assert_eq!(
            page.peek.peek_value(selector).await.unwrap(),
            "",
            "{selector} must stay empty"
        );
    }
    // The ordinary fields take text.
    for (selector, text) in [
        ("#coupon", "SPRING"),
        ("#notes", "Please ship on a pallet"),
        ("#email", "buyer@example.test"),
        ("#q", "rack server"),
    ] {
        page.guard.type_text(selector, text).await.unwrap();
        assert_eq!(page.peek.peek_value(selector).await.unwrap(), text);
    }
    // Navigation works, and a link click.
    page.guard.click("#to-catalog", false).await.unwrap();
    assert!(page.guard.url().await.unwrap().ends_with("/catalog"));
    let checkout = page._shop.url("/checkout");
    page.guard.navigate(&checkout).await.unwrap();
    assert!(page.guard.url().await.unwrap().ends_with("/checkout"));
    // Only web pages open.
    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,x",
    ] {
        assert!(
            matches!(
                page.guard.navigate(bad).await,
                Err(SurfaceError::UnsupportedUrl(_))
            ),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn the_listing_classifies_every_field_and_shows_no_value() {
    let mut page = open("/checkout", &[]).await;
    page.guard.type_text("#coupon", "SPRING").await.unwrap();
    let fields = page.guard.list_fields().await.unwrap();
    let class_of = |id: &str| {
        fields
            .iter()
            .find(|f| f.selector == format!("#{id}"))
            .unwrap_or_else(|| panic!("no #{id}"))
            .class
    };
    assert!(matches!(class_of("cc"), FieldClass::Payment(_)));
    assert_eq!(class_of("given"), FieldClass::Identity);
    assert_eq!(class_of("street"), FieldClass::Address);
    assert_eq!(class_of("coupon"), FieldClass::Other);
    assert!(fields.iter().find(|f| f.selector == "#coupon").unwrap().agent_may_type);
    assert!(!fields.iter().find(|f| f.selector == "#cc").unwrap().agent_may_type);
    assert!(
        !serde_json::to_string(&fields).unwrap().contains("SPRING"),
        "a listing never carries a value"
    );
}

#[tokio::test]
async fn card_and_iban_text_is_not_typed_into_any_field_and_selectors_must_be_exact() {
    let mut page = open("/checkout", &[]).await;
    for text in [CARD, "4242 4242 4242 4242", "DE89 3704 0044 0532 0130 00"] {
        assert!(
            matches!(
                page.guard.type_text("#notes", text).await,
                Err(SurfaceError::SensitiveValue { .. })
            ),
            "{text}"
        );
    }
    assert_eq!(page.peek.peek_value("#notes").await.unwrap(), "");
    // `input` matches many elements: no field is named, nothing is typed.
    assert!(matches!(
        page.guard.type_text("input", "x").await,
        Err(SurfaceError::Driver(DriverError::AmbiguousSelector { .. }))
    ));
    assert!(matches!(
        page.guard.type_text("#nope", "x").await,
        Err(SurfaceError::Driver(DriverError::NoSuchElement(_)))
    ));
    assert!(matches!(
        page.guard.type_text("###", "x").await,
        Err(SurfaceError::Driver(DriverError::InvalidSelector(_)))
    ));
    assert!(matches!(
        page.guard.type_text("h1", "x").await,
        Err(SurfaceError::Driver(DriverError::NotAField(_)))
    ));
}

#[tokio::test]
async fn a_field_that_changed_after_it_was_classified_receives_nothing() {
    let mut page = open("/checkout", &[]).await;
    // Classified as the coupon field; the value is aimed at the card number.
    let coupon = page.peek.describe("#coupon").await.unwrap();
    let error = page.peek.set_value("#cc", "x", &coupon).await.unwrap_err();
    assert!(matches!(error, DriverError::FieldChanged(_)), "{error:?}");
    assert_eq!(page.peek.peek_value("#cc").await.unwrap(), "");
    // The same descriptor with its own selector is accepted.
    page.peek.set_value("#coupon", "ok", &coupon).await.unwrap();
}

#[tokio::test]
async fn submitting_a_form_with_payment_fields_is_for_the_person_or_after_a_vault_fill() {
    let mut page = open("/checkout", &[]).await;
    assert!(matches!(
        page.guard.click("#pay-now", false).await,
        Err(SurfaceError::SubmitRefused { .. })
    ));
    assert!(page._shop.posts().is_empty(), "nothing was submitted");
    // A control that does not submit works, with or without the allowance.
    page.guard.click("#terms", false).await.unwrap();
    // Allowed after the vault fill: the order goes out with the page's fields.
    let authority = PaymentAuthority::for_site(SHOP_HOST).unwrap();
    page.guard.fill_payment(&authority, &card()).await.unwrap();
    page.guard.click("#pay-now", true).await.unwrap();
    let posts = page._shop.posts();
    assert_eq!(posts.len(), 1);
    assert!(
        posts[0].body.contains(&format!("card={CARD}")),
        "{}",
        posts[0].body
    );
}

#[tokio::test]
async fn the_vault_fill_enters_the_payment_fields_only_and_reports_roles_not_values() {
    let mut page = open("/checkout", &[]).await;
    let authority = PaymentAuthority::for_site(SHOP_HOST).unwrap();
    let report = page.guard.fill_payment(&authority, &card()).await.unwrap();
    assert_eq!(page.peek.peek_value("#cc").await.unwrap(), CARD);
    assert_eq!(page.peek.peek_value("#exp-m").await.unwrap(), "06");
    assert_eq!(page.peek.peek_value("#exp-y").await.unwrap(), "2031");
    assert_eq!(page.peek.peek_value("#cvc").await.unwrap(), "737");
    assert_eq!(
        page.peek.peek_value("#holder").await.unwrap(),
        "Pat Example"
    );
    // Identity, address and the IBAN (the card has none) are left to the person.
    for untouched in [
        "#given", "#street", "#postal", "#country", "#iban", "#coupon",
    ] {
        assert_eq!(
            page.peek.peek_value(untouched).await.unwrap(),
            "",
            "{untouched}"
        );
    }
    let shown = serde_json::to_string(&report).unwrap();
    for secret in [CARD, "737", "Pat Example", "2031"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(
        report.filled.contains(&"card number".to_string()),
        "{shown}"
    );
    assert!(
        report.left_for_person.iter().any(|c| c == "address"),
        "{shown}"
    );
    assert!(
        report.left_for_person.iter().any(|c| c == "identity"),
        "{shown}"
    );
}

#[tokio::test]
async fn the_vault_fill_refuses_the_wrong_site_an_insecure_origin_and_a_form_that_posts_elsewhere()
{
    // Another site than the payment's.
    let mut page = open("/checkout", &[]).await;
    let other = PaymentAuthority::for_site("pay.example.test").unwrap();
    match page.guard.fill_payment(&other, &card()).await.unwrap_err() {
        SurfaceError::PaymentRefused(PaymentRefusal::WrongSite { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(page.peek.peek_value("#cc").await.unwrap(), "");

    // The form posts to another origin than the page.
    let mut evil = open("/checkout-evil", &[]).await;
    let authority = PaymentAuthority::for_site(SHOP_HOST).unwrap();
    match evil.guard.fill_payment(&authority, &card()).await.unwrap_err() {
        SurfaceError::PaymentRefused(PaymentRefusal::FormPostsElsewhere { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(
        evil.peek.peek_value("#cc").await.unwrap(),
        "",
        "nothing is entered before every check passed"
    );

    // Plain http on a name that is not loopback: not a secure origin.
    let shop = FixtureShop::start();
    let port = shop_port(&shop);
    let rule = format!("--host-resolver-rules=MAP insecure.example.test 127.0.0.1:{port}");
    let browser = Browser::launch(
        &format!("http://insecure.example.test:{port}/checkout"),
        &[&rule],
    )
    .unwrap();
    let mut driver = browser.driver().await.unwrap();
    wait_for_start_page(&mut driver, "insecure.example.test", &shop, START_PAGE_WAIT)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut guard = GuardedSurface::new(driver);
    let authority = PaymentAuthority::for_site("insecure.example.test").unwrap();
    match guard.fill_payment(&authority, &card()).await.unwrap_err() {
        SurfaceError::PaymentRefused(PaymentRefusal::InsecureOrigin) => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_vault_fill_needs_a_field_for_the_methods_principal_detail() {
    let mut page = open("/catalog", &[]).await;
    let authority = PaymentAuthority::for_site(SHOP_HOST).unwrap();
    match page.guard.fill_payment(&authority, &card()).await.unwrap_err() {
        SurfaceError::PaymentRefused(PaymentRefusal::NoPaymentField(_)) => {}
        other => panic!("{other:?}"),
    }
}

/// A page that never loads is reported as that, naming what the browser shows
/// and that the shop was never asked, instead of surfacing later as a missing
/// element or an insecure origin (as on home-pc in November 2026, where a
/// locked desktop keyring held every request of the browser).
#[tokio::test]
async fn a_start_page_that_never_loads_is_reported_as_such() {
    let shop = FixtureShop::start();
    // The browser opens a page that is not the shop's, so the shop is never
    // asked for anything: what the keyring-blocked browser looked like.
    let browser = Browser::launch("about:blank", &[]).expect("launch Chromium");
    let mut driver = browser.driver().await.expect("attach to the page");
    let port = format!(":{}", shop_port(&shop));
    let error = wait_for_start_page(&mut driver, &port, &shop, std::time::Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(error.contains("the start page did not load"), "{error}");
    assert!(error.contains("is at about:blank"), "{error}");
    assert!(error.contains("received no request at all"), "{error}");
    assert!(error.contains("--password-store=basic"), "{error}");
    assert!(shop.received().is_empty());
}
