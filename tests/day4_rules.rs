use axum::http::HeaderMap;
use model_router_gateway::session::{
    clear_cookie, constant_time_eq, cookie_value, hmac_sha256, session_cookie, sha256,
    LoginLimiter, SessionSigner, ADMIN_COOKIE_NAME, LOGIN_WINDOW_MS,
};

#[test]
fn sha256_matches_known_test_vectors() {
    let empty = sha256(b"");
    assert_eq!(
        model_router_gateway::session::hex_encode(&empty),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let abc = sha256(b"abc");
    assert_eq!(
        model_router_gateway::session::hex_encode(&abc),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn hmac_sha256_matches_rfc4231_vector() {
    // RFC 4231 test case 2.
    let key = b"Jefe";
    let mac = hmac_sha256(key, b"what do ya want for nothing?");
    assert_eq!(
        model_router_gateway::session::hex_encode(&mac),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
}

#[test]
fn session_cookie_verifies_only_with_good_signature_and_before_expiry() {
    let signer = SessionSigner::with_ttl(&["secret-a", "pepper"], 3600);
    assert_eq!(signer.ttl_s(), 3600);
    let value = signer.sign_at(1_700_000_000);
    assert!(value.starts_with("v1.1700003600."), "{value}");
    assert!(signer.verify_at(&value, 1_700_000_000));
    assert!(signer.verify_at(&value, 1_700_003_599));
    assert!(!signer.verify_at(&value, 1_700_003_600), "expired");
    assert!(!signer.verify_at(&value, 1_700_004_000), "past expiry");

    // Tampered signature and tampered expiry are both rejected.
    let mut tampered = value.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == '0' { '1' } else { '0' });
    assert!(!signer.verify_at(&tampered, 1_700_000_000));
    let extended = value.replace("1700003600", "1800003600");
    assert!(!signer.verify_at(&extended, 1_700_000_000));
    assert!(!signer.verify_at("garbage", 1_700_000_000));
    assert!(!signer.verify_at("v2.1700003600.00", 1_700_000_000));

    // A different secret cannot verify the cookie.
    let other = SessionSigner::with_ttl(&["secret-b", "pepper"], 3600);
    assert!(!other.verify_at(&value, 1_700_000_000));
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(!constant_time_eq(b"abc", b"abd"));
    assert!(!constant_time_eq(b"abc", b"abcd"));
}

#[test]
fn session_cookie_attributes_are_http_only_and_clearable() {
    let cookie = session_cookie("v1.1.aa", 28800);
    assert!(cookie.starts_with("router_admin=v1.1.aa;"), "{cookie}");
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("SameSite=Lax"), "{cookie}");
    assert!(cookie.contains("Path=/admin"), "{cookie}");
    assert!(cookie.contains("Max-Age=28800"), "{cookie}");
    let cleared = clear_cookie();
    assert!(cleared.starts_with("router_admin=;"), "{cleared}");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    assert!(cleared.contains("HttpOnly"), "{cleared}");
}

#[test]
fn cookie_value_finds_named_cookie_among_others() {
    let mut headers = HeaderMap::new();
    headers.insert(
        "cookie",
        "other=1; router_admin=v1.123.abcd; more=2".parse().unwrap(),
    );
    assert_eq!(
        cookie_value(&headers, ADMIN_COOKIE_NAME),
        Some("v1.123.abcd")
    );
    assert_eq!(cookie_value(&headers, "missing"), None);
    let empty = HeaderMap::new();
    assert_eq!(cookie_value(&empty, ADMIN_COOKIE_NAME), None);
}

#[test]
fn login_limiter_allows_five_tries_per_minute_per_ip_then_429() {
    let limiter = LoginLimiter::new();
    let now = 1_700_000_000_000u64;
    for i in 1..=5 {
        assert!(
            limiter.try_acquire("203.0.113.7", now + i).is_ok(),
            "try {i}"
        );
    }
    let retry_after = limiter
        .try_acquire("203.0.113.7", now + 6)
        .expect_err("sixth try must be rejected");
    let minute_end = (now / LOGIN_WINDOW_MS + 1) * LOGIN_WINDOW_MS;
    assert_eq!(retry_after, (minute_end - (now + 6)).div_ceil(1000).max(1));
    // Other IPs have their own window.
    assert!(limiter.try_acquire("203.0.113.8", now + 6).is_ok());
    // Next minute window starts fresh.
    assert!(limiter.try_acquire("203.0.113.7", minute_end + 1).is_ok());
}
