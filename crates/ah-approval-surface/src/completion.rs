// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A confirmation Agent Harbor can verify (APR-AREQ3): the surface's page has
//! reached a page that only the completed step leads to (an order
//! confirmation, a transfer-accepted page), named by the request as a URL
//! prefix.

use url::Url;

/// Parse `raw` as an absolute `http` or `https` URL.
pub fn parse_web_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|error| format!("'{raw}' is not a URL: {error}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "'{raw}' must be an http or https URL, not '{other}'"
            ));
        }
    }
    if url.host_str().is_none() {
        return Err(format!("'{raw}' has no host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("'{raw}' must not carry credentials"));
    }
    Ok(url)
}

/// Whether `page` is at or under `prefix`: the same scheme, host and port (the
/// scheme's default filled in), and a path that is equal to the prefix's or
/// continues it at a segment boundary. Query and fragment are ignored.
pub fn url_is_under(page: &str, prefix: &str) -> bool {
    let (Ok(page), Ok(prefix)) = (Url::parse(page.trim()), Url::parse(prefix.trim())) else {
        return false;
    };
    if page.scheme() != prefix.scheme()
        || page.host_str().map(str::to_ascii_lowercase)
            != prefix.host_str().map(str::to_ascii_lowercase)
        || page.port_or_known_default() != prefix.port_or_known_default()
    {
        return false;
    }
    let wanted = prefix.path().trim_end_matches('/');
    let path = page.path();
    wanted.is_empty()
        || path == wanted
        || path.strip_prefix(wanted).is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_matching_is_by_origin_and_path_segment() {
        let prefix = "https://shop.example.test/order/confirmed";
        for (page, want) in [
            ("https://shop.example.test/order/confirmed", true),
            ("https://shop.example.test/order/confirmed/", true),
            ("https://shop.example.test/order/confirmed/42?x=1#y", true),
            ("https://SHOP.example.test:443/order/confirmed", true),
            ("https://shop.example.test/order/confirmed-not", false),
            ("https://shop.example.test/order", false),
            ("http://shop.example.test/order/confirmed", false),
            ("https://shop.example.test:8443/order/confirmed", false),
            ("https://shop.example.test.evil.test/order/confirmed", false),
            ("not a url", false),
        ] {
            assert_eq!(url_is_under(page, prefix), want, "{page}");
        }
        assert!(url_is_under(
            "https://shop.example.test/anything",
            "https://shop.example.test"
        ));
    }

    #[test]
    fn web_urls_are_http_with_a_host_and_no_credentials() {
        assert!(parse_web_url("https://shop.example.test/x").is_ok());
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
            "https://u:p@h.test/",
            "not a url",
        ] {
            assert!(parse_web_url(bad).is_err(), "{bad}");
        }
    }
}
