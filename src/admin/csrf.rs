//! Cross-site request forgery guard: a change must come from a page of
//! this site.

use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tracing::warn;

/// Refuses (`403`) any request but `GET`, `HEAD` and `OPTIONS` whose
/// `Origin` (or, without it, `Referer`) host is not the `Host` header.
///
/// Caddy passes `Host` through unchanged, so it is the name the browser
/// used. On top of the `SameSite=Strict` session cookie.
pub async fn same_origin(request: Request, next: Next) -> Response {
    if matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) || same_host(request.headers())
    {
        next.run(request).await
    } else {
        warn!(
            method = %request.method(),
            path = %request.uri().path(),
            "cross-origin admin request refused"
        );
        (StatusCode::FORBIDDEN, "cross-origin request refused").into_response()
    }
}

/// Whether the request's `Origin` or `Referer` names the `Host`.
fn same_host(headers: &HeaderMap) -> bool {
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let Some(host) = header(header::HOST) else {
        return false;
    };
    let source = match header(header::ORIGIN) {
        // Privacy-sensitive contexts send `Origin: null`: not ours.
        Some(origin) => origin,
        None => match header(header::REFERER) {
            Some(referer) => referer,
            None => return false,
        },
    };
    authority(source).is_some_and(|a| a.eq_ignore_ascii_case(host))
}

/// The `host[:port]` of an absolute `http(s)` URL.
fn authority(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    // No userinfo in an origin we trust.
    (!authority.is_empty() && !authority.contains('@')).then_some(authority)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(header::HeaderName, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn origin_or_referer_must_match_host() {
        use header::{HOST, ORIGIN, REFERER};
        let ok = [
            headers(&[(HOST, "a.org"), (ORIGIN, "https://a.org")]),
            headers(&[(HOST, "a.org:8443"), (ORIGIN, "https://A.org:8443")]),
            headers(&[(HOST, "a.org"), (REFERER, "https://a.org/admin/x?y")]),
        ];
        for h in ok {
            assert!(same_host(&h), "{h:?}");
        }
        let bad = [
            headers(&[(HOST, "a.org"), (ORIGIN, "https://evil.org")]),
            headers(&[(HOST, "a.org"), (ORIGIN, "null")]),
            headers(&[(HOST, "a.org"), (ORIGIN, "https://a.org.evil.org")]),
            headers(&[(HOST, "a.org"), (REFERER, "https://evil.org/https://a.org")]),
            headers(&[(HOST, "a.org"), (REFERER, "https://a.org@evil.org/")]),
            headers(&[(HOST, "a.org")]),
            headers(&[(ORIGIN, "https://a.org")]),
        ];
        for h in bad {
            assert!(!same_host(&h), "{h:?}");
        }
    }
}
