// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared raw file-content response helpers for snapshot-backed file reads.

use crate::error::{ServerError, ServerResult};
use axum::{
    body::Body,
    http::{
        HeaderMap, HeaderName, HeaderValue, StatusCode,
        header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE},
    },
    response::{IntoResponse, Response},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeHeaderError {
    Unsatisfiable,
}

pub(crate) fn raw_file_response(
    request_headers: &HeaderMap,
    bytes: Vec<u8>,
    content_type: &str,
    total_size_bytes: u64,
    extra_headers: &[(&'static str, String)],
) -> ServerResult<Response> {
    let range = match parse_range_header(request_headers.get(RANGE), total_size_bytes) {
        Ok(range) => range,
        Err(RangeHeaderError::Unsatisfiable) => {
            return Ok(range_not_satisfiable(total_size_bytes));
        }
    };

    let (status, start, end, body) = match range {
        Some((start, end)) => {
            let body = bytes[start as usize..=end as usize].to_vec();
            (StatusCode::PARTIAL_CONTENT, Some(start), Some(end), body)
        }
        None => (StatusCode::OK, None, None, bytes),
    };
    let body_len = body.len();

    let mut response = (status, Body::from(body)).into_response();
    let response_headers = response.headers_mut();
    response_headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response_headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .map_err(|err| ServerError::Internal(format!("invalid file content type: {err}")))?,
    );
    response_headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&body_len.to_string())
            .map_err(|err| ServerError::Internal(format!("invalid file content length: {err}")))?,
    );
    for (name, value) in extra_headers {
        response_headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_str(value)
                .map_err(|err| ServerError::Internal(format!("invalid {name} header: {err}")))?,
        );
    }
    if let (Some(start), Some(end)) = (start, end) {
        response_headers.insert(
            CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{total_size_bytes}"))
                .map_err(|err| ServerError::Internal(format!("invalid content range: {err}")))?,
        );
    }

    Ok(response)
}

fn parse_range_header(
    header: Option<&HeaderValue>,
    size_bytes: u64,
) -> Result<Option<(u64, u64)>, RangeHeaderError> {
    let Some(header) = header else {
        return Ok(None);
    };
    let value = header.to_str().map_err(|_| RangeHeaderError::Unsatisfiable)?;
    let spec = value.strip_prefix("bytes=").ok_or(RangeHeaderError::Unsatisfiable)?;
    if spec.contains(',') {
        return Err(RangeHeaderError::Unsatisfiable);
    }

    let (start_raw, end_raw) = spec.split_once('-').ok_or(RangeHeaderError::Unsatisfiable)?;
    if size_bytes == 0 {
        return Err(RangeHeaderError::Unsatisfiable);
    }

    if start_raw.is_empty() {
        let suffix_len = end_raw.parse::<u64>().map_err(|_| RangeHeaderError::Unsatisfiable)?;
        if suffix_len == 0 {
            return Err(RangeHeaderError::Unsatisfiable);
        }
        let start = size_bytes.saturating_sub(suffix_len);
        return Ok(Some((start, size_bytes - 1)));
    }

    let start = start_raw.parse::<u64>().map_err(|_| RangeHeaderError::Unsatisfiable)?;
    if start >= size_bytes {
        return Err(RangeHeaderError::Unsatisfiable);
    }

    let end = if end_raw.is_empty() {
        size_bytes - 1
    } else {
        end_raw
            .parse::<u64>()
            .map_err(|_| RangeHeaderError::Unsatisfiable)?
            .min(size_bytes - 1)
    };
    if end < start {
        return Err(RangeHeaderError::Unsatisfiable);
    }

    Ok(Some((start, end)))
}

fn range_not_satisfiable(size_bytes: u64) -> Response {
    let mut response = (StatusCode::RANGE_NOT_SATISFIABLE, Body::empty()).into_response();
    response.headers_mut().insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response.headers_mut().insert(
        CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes */{size_bytes}"))
            .expect("content range header is ASCII"),
    );
    response
}
