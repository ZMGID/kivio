use base64::Engine;
use kivio_link_proto::*;
use serde_json::json;

#[test]
fn ed25519_relay_jwt_roundtrip_strict_claims_and_clock_skew() {
    let host_key = Ed25519KeyPair::generate().expect("generate Ed25519 key");
    let pkcs8 = host_key.to_pkcs8_pem().expect("encode PKCS#8 PEM");
    let reloaded = Ed25519KeyPair::from_pkcs8_pem(&pkcs8).expect("reload PKCS#8 PEM");
    assert_eq!(host_key.public_key_pem(), reloaded.public_key_pem());
    assert_eq!(
        Some(host_key.thumbprint().to_string()),
        host_key_thumbprint(host_key.public_key_pem())
    );

    let env_id = "2f8a1e72-91ab-4d30-b9e1-123456789abc";
    let expected_issuer = env_issuer(env_id);
    let relay_issuer = "https://link.kivio.example/kivio-link";
    let now = 1_765_000_000;

    let claims = LinkProofClaims {
        iss: expected_issuer.clone(),
        aud: format!("{relay_issuer}/"),
        sub: env_id.to_string(),
        jti: "jti-001".to_string(),
        iat: now,
        exp: now + 300,
        environment_id: env_id.to_string(),
        environment_public_key: host_key.public_key_pem().to_string(),
        descriptor: json!({ "environmentId": env_id, "label": "Workstation" }),
        challenge: Some("chal-1".to_string()),
        nonce: Some("nonce-1".to_string()),
        scopes: vec!["managed_tunnels".to_string()],
    };

    let token = host_key
        .sign_jwt(LINK_PROOF_TYP, &claims)
        .expect("sign link proof");

    let opts = JwtVerifyOptions::new(
        host_key.public_key_pem(),
        LINK_PROOF_TYP,
        &expected_issuer,
        relay_issuer,
        now + 5,
    );
    let verified: LinkProofClaims = verify_ed25519_jwt(&token, &opts).expect("verify link proof");
    assert_eq!(verified.environment_id, env_id);
    assert_eq!(verified.nonce.as_deref(), Some("nonce-1"));

    // Wrong typ must fail
    let wrong_typ_opts = JwtVerifyOptions::new(
        host_key.public_key_pem(),
        MINT_RESPONSE_TYP,
        &expected_issuer,
        relay_issuer,
        now,
    );
    let err = verify_ed25519_jwt::<LinkProofClaims>(&token, &wrong_typ_opts).unwrap_err();
    assert_eq!(err.failure_reason(), "unexpected_typ");

    // Wrong key must fail with invalid_signature BEFORE time checks
    let attacker_key = Ed25519KeyPair::generate().expect("attacker key");
    let wrong_key_opts = JwtVerifyOptions::new(
        attacker_key.public_key_pem(),
        LINK_PROOF_TYP,
        &expected_issuer,
        relay_issuer,
        now - 10_000, // even if time is way off, invalid signature is reported first
    );
    let err = verify_ed25519_jwt::<LinkProofClaims>(&token, &wrong_key_opts).unwrap_err();
    assert_eq!(err, JwtVerifyError::InvalidSignature);

    // Valid signature + future iat (> clock_tolerance) -> explicit ClockSkew
    let skewed_opts = JwtVerifyOptions::new(
        host_key.public_key_pem(),
        LINK_PROOF_TYP,
        &expected_issuer,
        relay_issuer,
        now - 120,
    );
    let err = verify_ed25519_jwt::<LinkProofClaims>(&token, &skewed_opts).unwrap_err();
    assert!(err.is_clock_skew(), "expected clock_skew, got {err:?}");
    assert_eq!(err.failure_reason(), "clock_skew");

    // Valid signature + expired exp -> explicit Expired
    let expired_opts = JwtVerifyOptions::new(
        host_key.public_key_pem(),
        LINK_PROOF_TYP,
        &expected_issuer,
        relay_issuer,
        now + 400,
    );
    let err = verify_ed25519_jwt::<LinkProofClaims>(&token, &expired_opts).unwrap_err();
    assert!(err.is_expired(), "expected expired, got {err:?}");
    assert_eq!(err.failure_reason(), "expired");
}

#[test]
fn dpop_es256_proof_rfc7638_thumbprint_ath_and_clock_skew() {
    let kp = DpopKeyPair::generate();
    let pem = kp.to_pkcs8_pem().expect("encode P-256 PEM");
    let kp_from_pem = DpopKeyPair::from_pkcs8_pem(&pem).expect("decode P-256 PEM");
    let priv_jwk = kp.to_private_jwk();
    let kp_from_jwk = DpopKeyPair::from_private_jwk(&priv_jwk).expect("decode P-256 private JWK");
    assert_eq!(kp.thumbprint(), kp_from_pem.thumbprint());
    assert_eq!(kp.thumbprint(), kp_from_jwk.thumbprint());
    assert_eq!(kp.thumbprint().len(), 43);

    // Device verification code format XXXX-XXXX
    let code = connect_device_verification_code(kp.thumbprint());
    assert_eq!(code.len(), 9);
    assert_eq!(&code[4..5], "-");

    let url =
        "https://link.kivio.example/kivio-link/api/v1/environments/env-123/connect?foo=1#frag";
    let access_token = "cloud-access-token-xyz";
    let now = 1_765_000_000;
    let proof = kp
        .sign_proof("post", url, now, "dpop-jti-1", Some(access_token))
        .expect("sign DPoP proof");

    let mut input = DpopVerifyInput::new(
        Some(&proof),
        "POST",
        "https://link.kivio.example/kivio-link/api/v1/environments/env-123/connect",
        now + 10,
    );
    input.expected_thumbprint = Some(kp.thumbprint());
    input.expected_access_token = Some(access_token);

    let verified = verify_dpop_proof(&input).expect("verify DPoP proof");
    assert_eq!(verified.thumbprint, kp.thumbprint());
    assert_eq!(verified.jti, "dpop-jti-1");
    assert_eq!(verified.ath.as_deref(), Some(compute_dpop_ath(access_token).as_str()));

    // Wrong access token -> AccessTokenHashMismatch
    let mut bad_ath = input.clone();
    bad_ath.expected_access_token = Some("different-token");
    let err = verify_dpop_proof(&bad_ath).unwrap_err();
    assert_eq!(err.code, DpopFailureCode::AccessTokenHashMismatch);

    // URL mismatch (sub-path missing /kivio-link) -> UrlMismatch
    let mut bad_url = input.clone();
    bad_url.url = "https://link.kivio.example/api/v1/environments/env-123/connect";
    let err = verify_dpop_proof(&bad_url).unwrap_err();
    assert_eq!(err.code, DpopFailureCode::UrlMismatch);

    // Valid signature + clock skew > 300s -> explicit ClockSkew
    let mut skewed = input.clone();
    skewed.now_epoch_seconds = now + 600;
    let err = verify_dpop_proof(&skewed).unwrap_err();
    assert_eq!(err.code, DpopFailureCode::ClockSkew);
    assert_eq!(err.code.as_str(), "clock_skew");
    assert_eq!(err.server_time_ms, (now + 600) * 1_000);
}

#[test]
fn host_request_codes_and_tunnel_binary_json_framing_and_window() {
    let req_code = host_request_verification_code("hr_abc1234567890def", "thumb_xyz");
    assert_eq!(req_code.len(), 9);
    assert_eq!(&req_code[4..5], "-");
    assert_eq!(
        host_request_address_digest("  User@Example.COM "),
        host_request_address_digest("user@example.com")
    );
    assert_eq!(mask_email_address("zmair@example.com"), "z***@example.com");

    let frames = vec![
        TunnelFrame::Hello {
            protocol_version: TUNNEL_PROTOCOL_VERSION,
            environment_id: "env-1".to_string(),
            generation: 7,
            initial_stream_window: DEFAULT_INITIAL_STREAM_WINDOW,
        },
        TunnelFrame::Ping {
            seq: 42,
            sent_at_ms: 12345,
        },
        TunnelFrame::Pong {
            seq: 42,
            sent_at_ms: 12345,
            echoed_at_ms: 12350,
        },
        TunnelFrame::HttpRequestStart {
            stream_id: 1,
            method: "POST".to_string(),
            path_and_query: "/oauth/token?x=1".to_string(),
            headers: vec![("x-forwarded-prefix".to_string(), "/kivio-link/t/env-1".to_string())],
            end_stream: false,
        },
        TunnelFrame::HttpRequestBody {
            stream_id: 1,
            data: vec![0, 1, 2, 255, 128, 64],
            end_stream: true,
        },
        TunnelFrame::HttpResponseStart {
            stream_id: 1,
            status: 200,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            end_stream: false,
        },
        TunnelFrame::HttpResponseBody {
            stream_id: 1,
            data: b"{\"ok\":true}".to_vec(),
            end_stream: true,
        },
        TunnelFrame::WsOpen {
            stream_id: 3,
            path_and_query: "/ws/v1?ticket=t1".to_string(),
            headers: vec![],
            subprotocols: vec!["kivio.v1".to_string()],
        },
        TunnelFrame::WsOpenAck {
            stream_id: 3,
            status: 101,
            selected_subprotocol: Some("kivio.v1".to_string()),
            headers: vec![],
        },
        TunnelFrame::WsFrame {
            stream_id: 3,
            frame_kind: WsTunnelFrameKind::Text,
            data: b"{\"_tag\":\"Ping\"}".to_vec(),
        },
        TunnelFrame::WsClose {
            stream_id: 3,
            code: Some(1000),
            reason: Some("normal".to_string()),
        },
        TunnelFrame::StreamWindowUpdate {
            stream_id: 3,
            delta_bytes: 131_072,
        },
        TunnelFrame::StreamReset {
            stream_id: 1,
            reason: "client_disconnected".to_string(),
        },
    ];

    for frame in &frames {
        let bin = frame.encode_binary();
        let decoded_bin = TunnelFrame::decode_ws_message(true, &bin).expect("decode binary frame");
        assert_eq!(&decoded_bin, frame);

        let txt = frame.encode_json().expect("encode JSON frame");
        let decoded_txt =
            TunnelFrame::decode_ws_message(false, txt.as_bytes()).expect("decode text frame");
        assert_eq!(&decoded_txt, frame);
    }

    // Flow-control window backpressure & replenishment
    let mut win = StreamWindow::new(4096);
    assert_eq!(win.consume_send_budget(3000), 3000);
    assert_eq!(win.send_available(), 1096);
    assert_eq!(win.consume_send_budget(2000), 1096);
    assert_eq!(win.send_available(), 0);
    assert_eq!(win.consume_send_budget(100), 0); // backpressured!

    assert_eq!(win.record_consumed(1000), None);
    assert_eq!(win.record_consumed(1200), Some(2200)); // >= 50% threshold triggers update
    win.credit_send_window(2200).expect("credit window");
    assert_eq!(win.send_available(), 2200);
}

#[test]
fn all_relay_proof_types_and_dpop_security_invariants() {
    let relay_key = Ed25519KeyPair::generate().expect("relay key");
    let host_key = Ed25519KeyPair::generate().expect("host key");
    let relay_iss = "https://link.kivio.example/kivio-link";
    let env_id = "env-uuid-456";
    let host_iss = env_issuer(env_id);
    let now = 1_765_000_000;

    // Mint request & response
    let mint_req = MintRequestClaims {
        iss: relay_iss.to_string(),
        aud: host_iss.clone(),
        sub: "user-1".to_string(),
        jti: "mint-jti-1".to_string(),
        iat: now,
        exp: now + 120,
        environment_id: env_id.to_string(),
        client_proof_key_thumbprint: "thumb-client-1".to_string(),
        cnf: CnfJkt {
            jkt: "thumb-client-1".to_string(),
        },
        device_id: Some("iphone-1".to_string()),
        nonce: "nonce-mint-1".to_string(),
        scope: vec!["environment:connect".to_string()],
    };
    let mint_req_jwt = relay_key.sign_jwt(MINT_REQUEST_TYP, &mint_req).unwrap();
    let verified_mint_req: MintRequestClaims = verify_ed25519_jwt(
        &mint_req_jwt,
        &JwtVerifyOptions::new(
            relay_key.public_key_pem(),
            MINT_REQUEST_TYP,
            relay_iss,
            &host_iss,
            now,
        ),
    )
    .unwrap();
    assert_eq!(verified_mint_req, mint_req);

    let mint_res = MintResponseClaims {
        iss: host_iss.clone(),
        aud: relay_iss.to_string(),
        sub: env_id.to_string(),
        jti: "mint-res-jti-1".to_string(),
        iat: now,
        exp: now + 3600,
        environment_id: env_id.to_string(),
        client_proof_key_thumbprint: "thumb-client-1".to_string(),
        request_nonce: "nonce-mint-1".to_string(),
        credential: "boot_12345".to_string(),
    };
    let mint_res_jwt = host_key.sign_jwt(MINT_RESPONSE_TYP, &mint_res).unwrap();
    let verified_mint_res: MintResponseClaims = verify_ed25519_jwt(
        &mint_res_jwt,
        &JwtVerifyOptions::new(
            host_key.public_key_pem(),
            MINT_RESPONSE_TYP,
            &host_iss,
            relay_iss,
            now,
        ),
    )
    .unwrap();
    assert_eq!(verified_mint_res, mint_res);

    // Health request & response
    let health_req = HealthRequestClaims {
        iss: relay_iss.to_string(),
        aud: host_iss.clone(),
        sub: "user-1".to_string(),
        jti: "health-jti-1".to_string(),
        iat: now,
        exp: now + 120,
        environment_id: env_id.to_string(),
        nonce: "nonce-health-1".to_string(),
        scope: vec!["environment:status".to_string()],
    };
    let health_req_jwt = relay_key.sign_jwt(HEALTH_REQUEST_TYP, &health_req).unwrap();
    let verified_health_req: HealthRequestClaims = verify_ed25519_jwt(
        &health_req_jwt,
        &JwtVerifyOptions::new(
            relay_key.public_key_pem(),
            HEALTH_REQUEST_TYP,
            relay_iss,
            &host_iss,
            now,
        ),
    )
    .unwrap();
    assert_eq!(verified_health_req, health_req);

    let health_res = HealthResponseClaims {
        iss: host_iss.clone(),
        aud: relay_iss.to_string(),
        sub: env_id.to_string(),
        jti: "health-res-jti-1".to_string(),
        iat: now,
        exp: now + 120,
        environment_id: env_id.to_string(),
        request_nonce: "nonce-health-1".to_string(),
        status: "online".to_string(),
        descriptor: json!({ "environmentId": env_id, "alwaysOn": true }),
        checked_at: "2026-12-12T04:00:00Z".to_string(),
    };
    let health_res_jwt = host_key.sign_jwt(HEALTH_RESPONSE_TYP, &health_res).unwrap();
    let verified_health_res: HealthResponseClaims = verify_ed25519_jwt(
        &health_res_jwt,
        &JwtVerifyOptions::new(
            host_key.public_key_pem(),
            HEALTH_RESPONSE_TYP,
            &host_iss,
            relay_iss,
            now,
        ),
    )
    .unwrap();
    assert_eq!(verified_health_res, health_res);

    // Activity publish proof
    let act_claims = ActivityPublishClaims {
        iss: host_iss.clone(),
        aud: relay_iss.to_string(),
        sub: env_id.to_string(),
        jti: "act-jti-1".to_string(),
        iat: now,
        exp: now + 120,
        environment_id: env_id.to_string(),
        thread_id: "thread-99".to_string(),
        nonce: Some("act-nonce-1".to_string()),
        state: Some(AgentActivityStateDto {
            environment_id: env_id.to_string(),
            thread_id: "thread-99".to_string(),
            project_title: "kivio".to_string(),
            thread_title: "Fix tests".to_string(),
            phase: AgentAwarenessPhase::Running,
            headline: "Running cargo test".to_string(),
            detail: None,
            model_title: "Claude".to_string(),
            updated_at: "2026-12-12T04:00:00Z".to_string(),
            deep_link: None,
        }),
    };
    let act_jwt = host_key
        .sign_jwt(ACTIVITY_PUBLISH_TYP, &act_claims)
        .unwrap();
    let verified_act: ActivityPublishClaims = verify_ed25519_jwt(
        &act_jwt,
        &JwtVerifyOptions::new(
            host_key.public_key_pem(),
            ACTIVITY_PUBLISH_TYP,
            &host_iss,
            relay_iss,
            now,
        ),
    )
    .unwrap();
    assert_eq!(verified_act, act_claims);

    // DPoP header containing leaked private key field 'd' MUST be rejected as MalformedProof
    let dpop_kp = DpopKeyPair::generate();
    let priv_jwk = dpop_kp.to_private_jwk();
    let bad_header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "typ": "dpop+jwt",
            "alg": "ES256",
            "jwk": priv_jwk,
        }))
        .unwrap(),
    );
    let bad_payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "htm": "POST",
            "htu": "https://link.kivio.example/kivio-link/oauth/token",
            "iat": now,
            "jti": "j1",
        }))
        .unwrap(),
    );
    let forged = format!("{bad_header}.{bad_payload}.AAAA");
    let err = verify_dpop_proof(&DpopVerifyInput::new(
        Some(&forged),
        "POST",
        "https://link.kivio.example/kivio-link/oauth/token",
        now,
    ))
    .unwrap_err();
    assert_eq!(err.code, DpopFailureCode::MalformedProof);
}

#[test]
fn relay_status_response_serializes_expected_camel_case_fields() {
    let relay_key = Ed25519KeyPair::generate().expect("relay key");
    let dto = RelayStatusResponse {
        ok: true,
        service: "kivio-link".to_string(),
        version: "0.1.0".to_string(),
        started_at: "2026-12-12T06:00:00Z".to_string(),
        uptime_seconds: 128,
        server_time_ms: 1_765_519_328_000,
        relay_issuer: "https://link.kivio.example/kivio-link".to_string(),
        cloud_mint_public_key: relay_key.public_key_pem().to_string(),
        cloud_mint_key_thumbprint: relay_key.thumbprint().to_string(),
        active_tunnels: 3,
        password_auth_enabled: false,
        oauth_providers: vec![
            OAuthProviderStatus {
                id: "google".to_string(),
                enabled: true,
            },
            OAuthProviderStatus {
                id: "github".to_string(),
                enabled: false,
            },
        ],
    };
    let val = serde_json::to_value(&dto).expect("serialize RelayStatusResponse");
    assert_eq!(val["ok"], true);
    assert_eq!(val["service"], "kivio-link");
    assert_eq!(val["version"], "0.1.0");
    assert_eq!(val["startedAt"], "2026-12-12T06:00:00Z");
    assert_eq!(val["uptimeSeconds"], 128);
    assert_eq!(val["serverTimeMs"], 1_765_519_328_000_i64);
    assert_eq!(val["relayIssuer"], "https://link.kivio.example/kivio-link");
    assert_eq!(val["cloudMintPublicKey"], relay_key.public_key_pem());
    assert_eq!(val["cloudMintKeyThumbprint"], relay_key.thumbprint());
    assert_eq!(val["activeTunnels"], 3);
    assert_eq!(val["passwordAuthEnabled"], false);
    assert_eq!(val["oauthProviders"][0]["id"], "google");
    assert_eq!(val["oauthProviders"][0]["enabled"], true);
    assert_eq!(val["oauthProviders"][1]["id"], "github");
    assert_eq!(val["oauthProviders"][1]["enabled"], false);
    let roundtrip: RelayStatusResponse = serde_json::from_value(val).expect("deserialize");
    assert_eq!(roundtrip, dto);
}
