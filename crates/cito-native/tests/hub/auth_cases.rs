use super::*;

#[test]
fn oidc_network_errors_redact_discovery_paths_and_jwks_query_credentials() {
    use std::io::{BufRead, BufReader, Write};
    for jwks_failure in [false, true] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}/private-issuer", listener.local_addr().unwrap());
        let discovery =
            json!({"issuer":issuer,"jwks_uri":format!("{issuer}/keys?credential=private-query")})
                .to_string();
        let server = std::thread::spawn(move || {
            for index in 0..if jwks_failure { 2 } else { 1 } {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                drop(reader);
                let (status, body) = if jwks_failure && index == 0 {
                    ("200 OK", discovery.as_str())
                } else {
                    ("503 Service Unavailable", "private diagnostic")
                };
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let verifier = OidcVerifier::new(&issuer, "client").unwrap();
        let header = Header::new(Algorithm::EdDSA);
        let (_, key) = key_material(header.alg);
        let token = encode(&header, &json!({}), &key).unwrap();
        let error = verifier.verify(&token).unwrap_err();
        server.join().unwrap();
        assert!(
            error.starts_with(if jwks_failure {
                "AUTH_UNAVAILABLE: JWKS"
            } else {
                "AUTH_UNAVAILABLE: OIDC discovery"
            }),
            "{error}"
        );
        for secret in ["private-issuer", "private-query", "private diagnostic"] {
            assert!(!error.contains(secret), "{error}");
        }
    }
}

#[test]
fn health_advertises_names_without_disclosing_credentials() {
    for (mode, token) in [("none", None), ("token", Some("secret".into()))] {
        let mut auth = HubAuth::new(mode, token, None, None).unwrap();
        auth.advertise_name(None).unwrap();
        assert!(auth.health().get("oidc").is_none());
        assert_eq!(auth.health()["auth_mode"], mode);
        assert!(auth.health().get("name").is_none());
        assert!(auth.health().get("token").is_none());
    }
    let mut auth = HubAuth::new(
        "oidc",
        None,
        Some("https://id.example.com".into()),
        Some("client".into()),
    )
    .unwrap();
    assert_eq!(
        auth.health()["oidc"],
        json!({"issuer":"https://id.example.com","client_id":"client"})
    );
    auth.advertise_name(None).unwrap();
    assert_eq!(auth.health()["name"], "example");
    auth.advertise_name(Some(" __Work / Internal-- ")).unwrap();
    assert_eq!(auth.health()["name"], "Work-Internal");
    for raw in ["!!!", "local", "Local", "LOCAL"] {
        assert!(auth
            .advertise_name(Some(raw))
            .unwrap_err()
            .starts_with("INVALID_INPUT:"));
        assert_eq!(auth.health()["name"], "Work-Internal");
    }
    auth.redirect_port = Some(0);
    assert!(auth.health()["oidc"].get("redirect_port").is_none());
    auth.redirect_port = Some(65535);
    assert_eq!(auth.health()["oidc"]["redirect_port"], 65535);
}

#[test]
fn hub_landing_page_displays_the_advertised_name_in_an_adaptive_card() {
    use crate::core::hub::{HubEngine, TestDirectory, TestEngine};
    use std::{io::Write, net::TcpStream};

    let dir = TestDirectory(std::env::temp_dir().join(format!(
        "cito-hub-landing-{}",
        crate::support::random_uuid_v4()
    )));
    let engine = TestEngine(HubEngine::open(&dir).unwrap());
    for (mode, token, explicit, expected) in [
        ("none", None, None, None),
        ("token", Some("private-token"), None, None),
        (
            "token",
            Some("private-token"),
            Some("Acme Cloud"),
            Some("Acme-Cloud"),
        ),
    ] {
        let mut auth = HubAuth::new(mode, token.map(str::to_owned), None, None).unwrap();
        auth.advertise_name(explicit).unwrap();
        let server = engine.start_server("127.0.0.1", 0, auth).unwrap();
        let get = |path, headers| {
            let mut stream = TcpStream::connect(server.address).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: {}\r\n{headers}\r\n",
                server.address
            )
            .unwrap();
            let response = crate::plugins::read_http_response(&mut stream).unwrap();
            assert_eq!(response.status, 200);
            response.body
        };
        let health: Value = serde_json::from_str(&get("/health", "")).unwrap();
        assert_eq!(health["auth_mode"], mode);
        assert_eq!(
            health.get("name"),
            expected.map(|name| json!(name)).as_ref()
        );
        let path = "/?identity=private-subject";
        let body = get(path, "");
        if token.is_some() {
            assert_eq!(get(path, "Authorization: Bearer private-token\r\n"), body);
        }
        for part in [
            "<main><h1>Cito Hub</h1>",
            "--bg:#ECEFF3; --card:#FFFFFF",
            "@media (prefers-color-scheme: dark) { :root { --bg:#1E2024; --card:#26292E",
            "place-items:center",
            "border-radius:14px",
            "This Hub is running.",
            "Join from Clipboard",
            "review the Hub before joining",
            "Add Hub",
            "enter the Hub URL",
        ] {
            assert!(body.contains(part), "missing {part}");
        }
        // An unnamed landing page renders no name at all, including the OS hostname.
        let name = expected.map_or_else(String::new, |name| {
            format!("<p><strong>{name}</strong></p>")
        });
        assert!(body.contains(&format!("<h1>Cito Hub</h1>{name}\n<p>This Hub is running.")));
        for private in [
            "private-token",
            "private-subject",
            "Authorization code received",
        ] {
            assert!(!body.contains(private));
        }
    }
}

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{encode, EncodingKey, Header};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
fn key_material(alg: Algorithm) -> (Value, EncodingKey) {
    let mut jwk = json!({"kid":"test-key","alg":format!("{alg:?}"),"use":"sig"});
    let key = if matches!(
        alg,
        Algorithm::RS256 | Algorithm::RS384 | Algorithm::RS512 | Algorithm::PS256
    ) {
        let modulus = include_str!("fixtures/rsa-modulus.txt")
            .trim()
            .strip_prefix("Modulus=")
            .unwrap();
        let bytes: Vec<u8> = (0..modulus.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&modulus[i..i + 2], 16).unwrap())
            .collect();
        jwk["kty"] = json!("RSA");
        jwk["n"] = json!(URL_SAFE_NO_PAD.encode(bytes));
        jwk["e"] = json!("AQAB");
        EncodingKey::from_rsa_pem(include_bytes!("fixtures/rsa-private.pem")).unwrap()
    } else if matches!(alg, Algorithm::ES256 | Algorithm::ES384) {
        let (der, pem, size, curve): (&[u8], &[u8], usize, &str) = if alg == Algorithm::ES256 {
            (
                include_bytes!("fixtures/ec-public.der"),
                include_bytes!("fixtures/ec-private.pem"),
                32,
                "P-256",
            )
        } else {
            (
                include_bytes!("fixtures/p384-public.der"),
                include_bytes!("fixtures/p384-private.pem"),
                48,
                "P-384",
            )
        };
        let point = &der[der.len() - (size * 2 + 1)..];
        assert_eq!(point[0], 4);
        jwk["kty"] = json!("EC");
        jwk["crv"] = json!(curve);
        jwk["x"] = json!(URL_SAFE_NO_PAD.encode(&point[1..size + 1]));
        jwk["y"] = json!(URL_SAFE_NO_PAD.encode(&point[size + 1..]));
        EncodingKey::from_ec_pem(pem).unwrap()
    } else {
        assert_eq!(alg, Algorithm::EdDSA);
        let der = include_bytes!("fixtures/ed25519-public.der");
        jwk["kty"] = json!("OKP");
        jwk["crv"] = json!("Ed25519");
        jwk["x"] = json!(URL_SAFE_NO_PAD.encode(&der[der.len() - 32..]));
        EncodingKey::from_ed_pem(include_bytes!("fixtures/ed25519-private.pem")).unwrap()
    };
    (jwk, key)
}
fn verifier(alg: Algorithm) -> (KeyServer, OidcVerifier, EncodingKey) {
    let (jwk, key) = key_material(alg);
    let server = key_server(json!({"keys":[jwk]}));
    let verifier = OidcVerifier::new(&server.issuer, "client").unwrap();
    (server, verifier, key)
}
#[test]
fn mcp_metadata_and_health_use_only_the_validated_public_endpoint() {
    let issuer = "https://id.example.com/";
    let mut auth = HubAuth::new(
        "oidc",
        None,
        Some(issuer.into()),
        Some("https://desktop.example/mcp".into()),
    )
    .unwrap();
    assert_eq!(auth.health()["mcp_enabled"], false);
    assert_eq!(auth.health()["mcp_url"], Value::Null);
    assert!(auth
        .authenticate_mcp(&HashMap::new())
        .unwrap_err()
        .starts_with("AUTH_UNAVAILABLE:"));
    for mount in ["", "/teams/work", "/team%20name"] {
        let base = format!("https://hub.example{mount}");
        auth.set_mcp_config(Some(&format!("{base}///")), None)
            .unwrap();
        let resource = format!("{base}/mcp");
        let path = format!("/.well-known/oauth-protected-resource{mount}/mcp");
        assert_eq!(auth.health()["mcp_enabled"], true);
        assert_eq!(auth.health()["mcp_url"], resource);
        assert_eq!(
            auth.protected_resource_metadata(&path),
            Some(
                json!({"resource":resource,"authorization_servers":[issuer],"bearer_methods_supported":["header"]})
            )
        );
        assert_eq!(
            auth.protected_resource_metadata("/.well-known/oauth-protected-resource")
                .is_some(),
            mount.is_empty()
        );
        assert_eq!(
            auth.mcp_challenge(),
            format!("Bearer resource_metadata=\"https://hub.example{path}\"")
        );
    }
    let before = auth.health();
    for invalid in [
        "http://127.0.0.1",
        "https://@hub.example",
        "https://hub.example:0/path",
        "https://alice:secret@hub.example",
        "https://hub.example/?secret",
        "https://hub.example/#secret",
        "https://desktop.example/",
    ] {
        let error = auth.set_mcp_config(Some(invalid), None).unwrap_err();
        assert!(error.starts_with("INVALID_INPUT:"));
        assert!(!error.contains("secret"));
    }
    assert!(auth
        .set_mcp_config(None, Some("api, https://desktop.example/mcp"))
        .is_err());
    assert_eq!(auth.health(), before);
}

#[test]
fn mcp_verifies_access_audiences_without_accepting_desktop_identities() {
    let (jwk, key) = key_material(Algorithm::RS256);
    let server = key_server(json!({"keys":[jwk]}));
    let mut auth = HubAuth::new(
        "oidc",
        None,
        Some(server.issuer.clone()),
        Some("desktop".into()),
    )
    .unwrap();
    auth.set_mcp_config(Some("https://hub.example/work/"), Some("api, alternate"))
        .unwrap();
    auth.set_required_roles(Some("members")).unwrap();
    let verifier = auth.verifier.as_ref().unwrap();
    let resource = auth.mcp_url().unwrap();
    let now = crate::plugins::now_ms() / 1000;
    let claims = json!({"iss":server.issuer,"sub":"Subject A","aud":resource.as_str(),"exp":now+300,"iat":now,"roles":["members"]});
    let sign = |typ: Option<&str>, claims: &Value| {
        let mut header = Header::new(Algorithm::RS256);
        header.typ = typ.map(str::to_owned);
        encode(&header, claims, &key).unwrap()
    };
    let status = |err: String| {
        crate::core::http_boundary::legacy_hub_error(&err)
            .0
            .status()
    };
    for typ in [
        None,
        Some("JWT"),
        Some("jwt"),
        Some("at+jwt"),
        Some("application/at+jwt"),
    ] {
        let token = sign(typ, &claims);
        let headers = HashMap::from([
            ("authorization".into(), format!("Bearer {token}")),
            ("x-cito-user".into(), "untrusted".into()),
        ]);
        let principal = auth.authenticate_mcp(&headers).unwrap();
        assert_eq!(
            principal["principal_id"],
            format!("oidc:{}|Subject A", server.issuer)
        );
        assert_eq!(principal["owner_user"], "subject_a");
    }
    let mut access = claims.clone();
    access["aud"] = json!(["other", "alternate"]);
    assert!(verifier.verify_mcp(&sign(Some("at+jwt"), &access)).is_ok());
    let mut desktop = claims.clone();
    desktop["aud"] = json!("desktop");
    assert!(verifier.verify(&sign(Some("JWT"), &desktop)).is_ok());
    assert_eq!(
        status(
            verifier
                .verify(&sign(Some("at+jwt"), &desktop))
                .unwrap_err()
        ),
        401
    );
    assert_eq!(
        status(
            verifier
                .verify_mcp(&sign(Some("other"), &claims))
                .unwrap_err()
        ),
        401
    );
    for (field, value) in [
        ("aud", json!("desktop")),
        ("aud", json!("other")),
        ("aud", json!(["api", "desktop"])),
        ("nonce", Value::Null),
        ("nonce", json!("desktop-nonce")),
        ("iat", json!(now + 100)),
        ("iss", json!("https://other.example")),
        ("exp", json!(now - 60)),
        ("nbf", json!(now + 100)),
        ("sub", json!("")),
    ] {
        let mut invalid = claims.clone();
        invalid[field] = value;
        assert_eq!(
            status(verifier.verify_mcp(&sign(None, &invalid)).unwrap_err()),
            401,
            "{field}"
        );
    }
    let mut no_role = claims.clone();
    no_role.as_object_mut().unwrap().remove("roles");
    assert_eq!(
        status(verifier.verify_mcp(&sign(None, &no_role)).unwrap_err()),
        403
    );
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
    let token = sign(Some("at+jwt"), &claims);
    let (message, sig) = token.rsplit_once('.').unwrap();
    let mut sig = URL_SAFE_NO_PAD.decode(sig).unwrap();
    sig[0] ^= 1;
    assert_eq!(
        status(
            verifier
                .verify_mcp(&format!("{message}.{}", URL_SAFE_NO_PAD.encode(sig)))
                .unwrap_err()
        ),
        401
    );
    *server.keys.lock().unwrap() = json!({"error":"keys unavailable"});
    let mut fresh = HubAuth::new(
        "oidc",
        None,
        Some(server.issuer.clone()),
        Some("desktop".into()),
    )
    .unwrap();
    fresh
        .set_mcp_config(Some("https://hub.example/work"), None)
        .unwrap();
    let err = fresh
        .authenticate_mcp(&HashMap::from([(
            "authorization".into(),
            format!("Bearer {token}"),
        )]))
        .unwrap_err();
    assert_eq!(err, "AUTH_UNAVAILABLE: Invalid JWKS JSON");
    assert_eq!(status(err), 503);
}

#[test]
fn oidc_management_policy_grants_and_decisions_require_human_audience() {
    use crate::core::hub::{HubEngine, TestDirectory, TestEngine};
    let (issuer, _, key) = verifier(Algorithm::RS256);
    let now = crate::plugins::now_ms() / 1000;
    let mut claims =
        json!({"iss":issuer.issuer,"aud":"client","sub":"alice","iat":now,"exp":now+60});
    let sign = |claims: &Value| {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test-key".into());
        encode(&header, claims, &key).unwrap()
    };
    let desktop = sign(&claims);
    claims["aud"] = json!("api");
    let mcp = sign(&claims);
    claims["aud"] = json!(["api", "client"]);
    claims["azp"] = json!("client");
    let mixed = sign(&claims);
    let mut auth = HubAuth::new(
        "oidc",
        None,
        Some(issuer.issuer.clone()),
        Some("client".into()),
    )
    .unwrap();
    auth.set_mcp_config(Some("https://hub.example"), Some("api"))
        .unwrap();
    let dir = TestDirectory(std::env::temp_dir().join(format!(
        "cito-management-{}",
        crate::support::random_uuid_v4()
    )));
    let engine = TestEngine(HubEngine::open_with_auth_mode(&dir, "oidc").unwrap());
    let server = engine.start_server("127.0.0.1", 0, auth).unwrap();
    let client = |token: &str| {
        crate::core::transport::HubClient::new(
            "work".into(),
            json!({"url":format!("http://{}",server.address),"authMode":"oidc","token":token}),
            "alice",
            None,
        )
    };
    assert_eq!(
        client(&desktop)
            .rpc("management_policy", &json!({}))
            .unwrap()["policy"],
        "ask"
    );
    for token in [&mcp, &mixed] {
        let caller = client(token);
        for (op, p) in [
            (
                "management_policy",
                json!({"policy":"allow","management_mcp":false}),
            ),
            ("session_grants", json!({"revoke_grant_id":"other"})),
            (
                "approval_decide",
                json!({"approval_id":"ap_unknown","decision":"trust"}),
            ),
        ] {
            assert_eq!(
                caller.rpc(op, &p).unwrap_err(),
                "FORBIDDEN: Human management authority required"
            );
        }
        assert!(caller
            .rpc(
                "human_channels_configure",
                &json!({"plugin_id":"sample","inbound_mode":"primary"})
            )
            .is_err());
    }
    assert_eq!(
        client(&desktop)
            .rpc("management_policy", &json!({}))
            .unwrap()["policy"],
        "ask"
    );
    assert_eq!(
        client(&desktop)
            .rpc("management_policy", &json!({"policy":"off"}))
            .unwrap()["policy"],
        "off"
    );
    server.shutdown();
}

#[test]
fn mcp_static_and_local_credentials_cannot_select_another_user() {
    for mode in ["none", "token"] {
        let auth = HubAuth::new(mode, Some("secret".into()), None, None).unwrap();
        let mut headers = HashMap::from([("authorization".into(), "Bearer secret".into())]);
        let expected = auth.authenticate_mcp(&headers).unwrap();
        assert_eq!(expected["owner_user"], "local");
        assert_eq!(
            expected["principal_id"],
            if mode == "token" {
                "token#hub"
            } else {
                "none#local"
            }
        );
        headers.insert("x-cito-user".into(), "alice".into());
        assert_eq!(auth.authenticate_mcp(&headers).unwrap(), expected);
        assert_eq!(auth.authenticate(&headers).unwrap()["owner_user"], "alice");
        assert_eq!(auth.health()["mcp_enabled"], true);
        if mode == "token" {
            headers.remove("authorization");
            headers.insert("x-cito-token".into(), "secret".into());
            assert!(auth.authenticate_mcp(&headers).is_err());
            headers.insert("authorization".into(), "Bearer wrong".into());
            assert!(auth.authenticate_mcp(&headers).is_err());
        }
    }
}

#[test]
fn required_oidc_roles_validate_configuration() {
    let mut auth = HubAuth::new(
        "oidc",
        None,
        Some("https://id.example.com".into()),
        Some("client".into()),
    )
    .unwrap();
    for invalid in [
        "",
        "  ",
        ",",
        "engineering,",
        ",cito-access",
        "engine\nring",
    ] {
        assert_eq!(
            auth.set_required_roles(Some(invalid)).unwrap_err(),
            "INVALID_INPUT: Invalid CITO_OIDC_REQUIRED_ROLE"
        );
    }
    for (mode, token) in [("none", None), ("token", Some("shared-token".into()))] {
        let mut auth = HubAuth::new(mode, token, None, None).unwrap();
        auth.set_required_roles(None).unwrap();
        assert_eq!(
            auth.set_required_roles(Some("cito-access")).unwrap_err(),
            "INVALID_INPUT: CITO_OIDC_REQUIRED_ROLE requires oidc auth mode"
        );
    }
}

#[test]
fn required_oidc_roles_gate_verified_tokens_for_rpc_and_events() {
    use crate::core::hub::{HubEngine, TestDirectory, TestEngine};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;

    let (issuer, verifier, key) = verifier(Algorithm::RS256);
    let now = crate::plugins::now_ms() / 1000;
    let claims = json!({"iss":issuer.issuer,"aud":"client","sub":"alice","iat":now,"exp":now+60});
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let sign = |claims: &Value| encode(&header, claims, &key).unwrap();
    let missing_role = sign(&claims);
    assert_eq!(verifier.verify(&missing_role).unwrap()["sub"], "alice");

    let mut auth = HubAuth::new(
        "oidc",
        None,
        Some(issuer.issuer.clone()),
        Some("client".into()),
    )
    .unwrap();
    auth.set_required_roles(Some("engineering, cito-access"))
        .unwrap();
    auth.set_required_roles(None).unwrap();
    let mut tokens = vec![(missing_role, false)];
    for (roles, allowed) in [
        (json!(["cito-access"]), true),
        (json!([" engineering "]), true),
        (json!([{"name":"cito-access","isEnabled":true}]), true),
        (json!([{"name":" cito-access "}]), true),
        (json!([{"name":"cito-access","isEnabled":null}]), true),
        (json!([{"name":"cito-access","isEnabled":false}]), false),
        (json!([{"name":"cito-access","isEnabled":"true"}]), false),
        (json!([{"name":"cito-access","isEnabled":1}]), false),
        (json!([{"name":"cito-access","isEnabled":[]}]), false),
        (json!([{"name":"cito-access","isEnabled":{}}]), false),
        (json!(["Cito-Access"]), false),
        (json!([{"name":42}, null]), false),
        (json!("cito-access"), false),
    ] {
        let mut claims = claims.clone();
        claims["roles"] = roles;
        tokens.push((sign(&claims), allowed));
    }
    let verifier = auth.verifier.as_ref().unwrap();
    for (token, allowed) in &tokens {
        if *allowed {
            assert_eq!(verifier.verify(token).unwrap()["sub"], "alice");
        } else {
            assert_eq!(
                verifier.verify(token).unwrap_err(),
                "FORBIDDEN: Account lacks required OIDC role"
            );
        }
    }
    let mut invalid_subject = claims.clone();
    invalid_subject["sub"] = json!("");
    assert!(verifier
        .verify(&sign(&invalid_subject))
        .unwrap_err()
        .starts_with("AUTHORIZATION_VIOLATION:"));

    let dir = TestDirectory(std::env::temp_dir().join(format!(
        "cito-oidc-roles-{}",
        crate::support::random_uuid_v4()
    )));
    let engine = TestEngine(HubEngine::open(&dir).unwrap());
    let server = engine.start_server("127.0.0.1", 0, auth).unwrap();
    let client = |token: &str| {
        crate::core::transport::HubClient::new(
            "work".into(),
            json!({"url":format!("http://{}",server.address),"authMode":"oidc","token":token}),
            "alice",
            None,
        )
    };
    let denied = client(&tokens[0].0);
    assert_eq!(
        denied.rpc("kv_keys", &json!({})).unwrap_err(),
        "FORBIDDEN: Account lacks required OIDC role"
    );
    assert_eq!(denied.capabilities()["auth_valid"], false);
    assert_eq!(denied.connection_status(), "auth_required");
    assert_eq!(
        denied.rpc("kv_keys", &json!({})).unwrap_err(),
        "FORBIDDEN: Account lacks required OIDC role"
    );

    let denied_events = client(&tokens[0].0);
    let before = denied_events.event_revision();
    let worker = denied_events.start_events().unwrap();
    denied_events.wait_for_event(before, std::time::Instant::now() + Duration::from_secs(2));
    denied_events.close();
    worker.join().unwrap();
    assert_eq!(denied_events.capabilities()["auth_valid"], false);
    assert_eq!(denied_events.capabilities()["sse_live"], false);

    let allowed = client(&tokens[1].0);
    let mut account = allowed
        .rpc(
            "account_info",
            &json!({"principal_id":"spoofed","sub":"other"}),
        )
        .unwrap();
    let principal = format!("oidc:{}|alice", issuer.issuer);
    assert_eq!(account["principal_id"], principal);
    assert_eq!(account["sub"], "alice");
    let admin = account["can_configure_hub"].as_bool().unwrap();
    account["name"] = json!("work");
    account["status"] = json!(allowed.connection_status());
    for can_configure in [admin, !admin] {
        account["can_configure_hub"] = json!(can_configure);
        let copy = crate::core::cli::format_status(&json!({"hubs":[account]}));
        for detail in [
            "Principal ID:",
            "OIDC subject:",
            "alice",
            principal.as_str(),
        ] {
            assert!(
                !copy.contains(detail),
                "human status disclosed OIDC identity"
            );
        }
        assert_eq!(copy.contains("Hub administrator: yes"), can_configure);
        assert_eq!(copy.contains("Hub administrator: no"), !can_configure);
    }
    for (subject, expected) in [
        ("invalid", "PERMISSIONS_VIOLATION: invalid subject"),
        (
            "cito.ack.missing",
            "FORBIDDEN: target registration not found",
        ),
    ] {
        assert_eq!(
            allowed
                .rpc("nc_subscribe_check", &json!({"subject":subject}))
                .unwrap_err(),
            expected
        );
        assert_eq!(allowed.capabilities()["auth_valid"], true);
        assert_eq!(allowed.connection_status(), "connected");
    }
    let private = allowed
        .rpc(
            "human_inbox_update",
            &json!({"expected_control_revision":1,"scope":"self"}),
        )
        .unwrap();
    let mut bob = claims;
    bob["sub"] = json!("bob");
    bob["roles"] = json!(["cito-access"]);
    let bob = client(&sign(&bob));
    let id = crate::core::identity::listener_id(&principal, "fixture", "work");
    let mut registration = json!({"listener_id":id,"principal_id":principal,"owner_user":"alice",
        "harness":"fixture","session_id":"work","state":"ACTIVE","scope":"self","binding_generation":1,
        "channels":{"mac:fixture":{"host_id":"mac","state":"ACTIVE","owner_token":"owner"}}});
    let revision = allowed
        .rpc("kv_create", &json!({"key":id,"data":registration}))
        .unwrap()["revision"]
        .clone();
    let saved = allowed.rpc("kv_get", &json!({"key":id})).unwrap();
    assert_eq!(saved["revision"], revision);
    assert!(bob
        .rpc("kv_put", &json!({"key":id,"data":registration}))
        .unwrap_err()
        .starts_with("PERMISSIONS_VIOLATION:"));
    registration["channels"]["mac:fixture"]["host_id"] = json!("hub");
    registration["channels"]["mac:fixture"]["lease_until_ms"] = Value::Null;
    assert_eq!(
        allowed
            .rpc(
                "kv_update",
                &json!({"key":id,"revision":revision,"data":registration})
            )
            .unwrap_err(),
        "FORBIDDEN: Reserved Hub channel"
    );
    let unchanged = allowed.rpc("kv_get", &json!({"key":id})).unwrap();
    assert_eq!(unchanged["revision"], revision);
    assert_eq!(unchanged["value_b64"], saved["value_b64"]);

    let target = private["record"]["listener_id"].as_str().unwrap();
    assert_eq!(
        bob.rpc(
            "js_publish",
            &json!({"subject":format!("cito.signal.{target}"),"data":"{}"})
        )
        .unwrap_err(),
        "FORBIDDEN_TARGET_SCOPE: target is private"
    );
    assert_eq!(bob.capabilities()["auth_valid"], true);
    bob.rpc("kv_keys", &json!({})).unwrap();

    let body = r#"{"op":"kv_keys"}"#;
    for (token, allowed) in tokens {
        for (method, path, body) in [("POST", "/v1/rpc", body), ("GET", "/v1/events", "")] {
            let mut stream = TcpStream::connect(server.address).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(stream, "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", server.address, body.len()).unwrap();
            let mut status = String::new();
            BufReader::new(stream).read_line(&mut status).unwrap();
            assert_eq!(
                status.split_whitespace().nth(1),
                Some(if allowed { "200" } else { "403" }),
                "{method} {path}: {status}"
            );
        }
    }
}

#[test]
fn missing_kid_selects_only_an_unambiguous_eligible_signing_key() {
    check_key_selection(false);
}

#[test]
fn shared_kid_selects_only_one_compatible_verification_key() {
    check_key_selection(true);
}
fn check_key_selection(with_kid: bool) {
    let (signing, key) = key_material(Algorithm::RS256);
    let mut encryption = signing.clone();
    encryption["use"] = json!("enc");
    let mut other_alg = signing.clone();
    other_alg["alg"] = json!("RS512");
    let mut keys = vec![
        json!({"kty":"OKP","crv":"X25519","kid":"encryption","x":"example"}),
        encryption,
        other_alg,
        signing.clone(),
    ];
    let mut header = Header::new(Algorithm::RS256);
    if with_kid {
        header.kid = Some("test-key".into());
        let mut other = signing.clone();
        other["kid"] = json!("other-key");
        keys.push(other);
    }
    let server = key_server(json!({"keys":keys}));
    let claims = json!({"iss":server.issuer,"aud":"client","sub":"alice","iat":crate::plugins::now_ms()/1000,"exp":crate::plugins::now_ms()/1000+60});
    let jwt = encode(&header, &claims, &key).unwrap();
    let check = || {
        OidcVerifier::new(&server.issuer, "client")
            .unwrap()
            .verify(&jwt)
    };
    assert_eq!(check().unwrap()["sub"], "alice");
    keys.push(signing);
    *server.keys.lock().unwrap() = json!({"keys":keys});
    assert!(check().unwrap_err().starts_with("AUTHORIZATION_VIOLATION:"));
}

#[test]
fn real_supported_asymmetric_signatures_and_claim_validation() {
    for alg in [
        Algorithm::RS256,
        Algorithm::RS384,
        Algorithm::RS512,
        Algorithm::PS256,
        Algorithm::ES256,
        Algorithm::ES384,
        Algorithm::EdDSA,
    ] {
        let (server, v, key) = verifier(alg);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = json!({"iss":server.issuer,"sub":"subject","aud":["other","client"],"azp":"client","iat":now,"exp":now+300,"nbf":now-1,"preferred_username":"alice.smith"});
        let mut header = Header::new(alg);
        header.kid = Some("test-key".into());
        let signed = |claims: &Value| encode(&header, claims, &key).unwrap();
        let token = signed(&claims);
        let principal = v.verify(&token).unwrap();
        assert_eq!(
            principal["principal_id"],
            format!("oidc:{}|subject", server.issuer)
        );
        assert_eq!(principal["owner_user"], "alice.smith");
        let mut fallback = claims.clone();
        fallback["preferred_username"] = Value::Null;
        fallback["email"] = json!("alice@example.com");
        assert_eq!(v.verify(&signed(&fallback)).unwrap()["owner_user"], "alice");
        for (k, value) in [
            ("iss", json!("https://other.example.com")),
            ("aud", json!("other")),
            ("azp", json!("other")),
            ("azp", Value::Null),
            ("exp", json!(now - 30)),
            ("iat", json!("invalid")),
            ("nbf", json!(now + 60)),
            ("nbf", json!("invalid")),
            ("sub", json!("")),
        ] {
            let mut invalid = claims.clone();
            invalid[k] = value;
            assert!(
                v.verify(&signed(&invalid)).is_err(),
                "{alg:?}: accepted invalid {k}"
            );
        }
        let mut missing_iat = claims.clone();
        missing_iat.as_object_mut().unwrap().remove("iat");
        assert!(v.verify(&signed(&missing_iat)).unwrap_err().contains("iat"));
        let mut parts: Vec<String> = token.split('.').map(String::from).collect();
        let mut sig = URL_SAFE_NO_PAD.decode(&parts[2]).unwrap();
        sig[0] ^= 1;
        parts[2] = URL_SAFE_NO_PAD.encode(sig);
        assert!(v.verify(&parts.join(".")).is_err());
        let mut wrong = Header::new(Algorithm::HS256);
        wrong.kid = Some("test-key".into());
        let token = encode(&wrong, &claims, &EncodingKey::from_secret(b"wrong")).unwrap();
        assert!(v.verify(&token).is_err());
    }
}
#[test]
fn https_discovery_jwks_fetch_and_unknown_kid_refresh() {
    use base64::engine::general_purpose::STANDARD;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    listener.set_nonblocking(true).unwrap();
    let discovery = json!({"issuer":issuer,"jwks_uri":format!("{issuer}/keys.json")}).to_string();
    let (jwk, key) = key_material(Algorithm::RS256);
    let keys = Arc::new(Mutex::new(json!({"keys":[jwk]})));
    let cert = rustls::pki_types::CertificateDer::from(
        include_bytes!("fixtures/localhost-cert.der").to_vec(),
    );
    let pem = include_str!("fixtures/localhost-key.pem")
        .lines()
        .filter(|line| !line.starts_with("---"))
        .collect::<String>();
    let tls_key = rustls::pki_types::PrivatePkcs8KeyDer::from(STANDARD.decode(pem).unwrap());
    let config = Arc::new(
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], tls_key.into())
            .unwrap(),
    );
    struct TlsServer {
        stop: Arc<AtomicBool>,
        worker: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for TlsServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(worker) = self.worker.take() {
                let result = worker.join();
                if !std::thread::panicking() {
                    result.unwrap();
                }
            }
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let served_keys = keys.clone();
    let worker = std::thread::spawn(move || {
        while !stopped.load(Ordering::SeqCst) {
            let socket = match listener.accept() {
                Ok((socket, _)) => socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut tls = rustls::StreamOwned::new(
                rustls::ServerConnection::new(config.clone()).unwrap(),
                socket,
            );
            let mut reader = BufReader::new(&mut tls);
            let mut request = String::new();
            assert!(reader.read_line(&mut request).unwrap() > 0);
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            drop(reader);
            let body = match request.split_whitespace().nth(1).unwrap() {
                "/.well-known/openid-configuration" => discovery.clone(),
                "/keys.json" => served_keys.lock().unwrap().to_string(),
                path => panic!("Unexpected OIDC request path: {path}"),
            };
            write!(
                tls,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            tls.conn.send_close_notify();
            tls.flush().unwrap();
        }
    });
    let _server = TlsServer {
        stop,
        worker: Some(worker),
    };
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert).unwrap();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let cooldown = Duration::from_millis(150);
    let mut verifier =
        OidcVerifier::with_cache_policy(&issuer, "client", Duration::from_secs(300), cooldown)
            .unwrap();
    verifier.tls = Arc::new(tls);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({"iss":issuer,"aud":"client","sub":"subject","iat":now,"exp":now+300});
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let token = encode(&header, &claims, &key).unwrap();
    verifier.verify(&token).unwrap();
    keys.lock().unwrap()["keys"][0]["kid"] = json!("rotated-key");
    header.kid = Some("rotated-key".into());
    let token = encode(&header, &claims, &key).unwrap();
    assert!(verifier
        .verify(&token)
        .unwrap_err()
        .starts_with("AUTHORIZATION_VIOLATION"));
    std::thread::sleep(cooldown);
    verifier.verify(&token).unwrap();
}
#[test]
fn blank_environment_is_unset_and_explicit_auth_is_validated() {
    assert_eq!(
        crate::core::identity::principal("Alice.Example")["principal_id"],
        "none#alice.example"
    );
    assert!(HubAuth::new("token", Some("".into()), None, None)
        .err()
        .unwrap()
        .contains("CITO_HUB_TOKEN"));
    assert!(HubAuth::new("oidc", None, None, None)
        .err()
        .unwrap()
        .contains("CITO_OIDC_ISSUER"));
    assert!(HubAuth::new("invalid", None, None, None)
        .err()
        .unwrap()
        .contains("CITO_AUTH_MODE"));
    assert!(OidcVerifier::new("https://id.example.com", "")
        .err()
        .unwrap()
        .contains("CITO_OIDC_CLIENT_ID"));
    use crate::core::config::{admit_hub_config, HubProbeOutcome};
    let admit = |url, token| {
        admit_hub_config(
            &Value::Null,
            json!({"url":url,"user":"alice","authMode":"token","token":token}),
            true,
            false,
            Some(HubProbeOutcome::Skipped),
        )
    };
    for invalid in [" leading", "trailing ", "embedded\x01control"] {
        assert!(HubAuth::new("token", Some(invalid.into()), None, None).is_err());
        assert!(OidcVerifier::new("https://id.example.com", invalid).is_err());
        for url in ["http://127.0.0.1:4291", "local://"] {
            assert!(admit(url, invalid)
                .unwrap_err()
                .contains("Invalid Hub token"));
        }
    }
    let saved = admit("http://127.0.0.1:4291", "fixture-token").unwrap().0;
    assert_eq!(saved["authMode"], "token");
    assert_eq!(saved["token"], "fixture-token");
    assert_eq!(
        admit("local://", "fixture-token").unwrap().0["authMode"],
        "none"
    );
    for url in [
        "http://id.example.com",
        "http://localhost:9000",
        "http://127.0.0.2:9000",
        "https://secret-user:secret-pass@id.example.com",
        "https://id.example.com?query=secret-pass",
        "https://id.example.com#secret-pass",
    ] {
        let error = OidcVerifier::new(url, "client").err().unwrap();
        assert!(error.contains("CITO_OIDC_ISSUER"));
        assert!(!error.contains("secret-pass"));
    }
    assert!(OidcVerifier::new("http://127.0.0.1:9000", "client").is_ok());
}

struct KeyServer {
    issuer: String,
    keys: Arc<Mutex<Value>>,
    requests: Arc<AtomicUsize>,
    discovery_requests: Arc<AtomicUsize>,
    discovery: Arc<Mutex<Value>>,
    stopped: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Drop for KeyServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.worker.take().unwrap().join().unwrap();
    }
}
fn key_server(keys: Value) -> KeyServer {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let issuer = format!("http://{}/", listener.local_addr().unwrap());
    let keys = Arc::new(Mutex::new(keys));
    let served_keys = keys.clone();
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let requested = requests.clone();
    let discovery_requests = Arc::new(AtomicUsize::new(0));
    let discovery_requested = discovery_requests.clone();
    let discovery = Arc::new(Mutex::new(
        json!({"issuer":issuer,"jwks_uri":format!("{issuer}keys.json")}),
    ));
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = stopped.clone();
    let advertised = discovery.clone();
    let worker = std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let body = if path == "/.well-known/openid-configuration" {
                        discovery_requested.fetch_add(1, Ordering::SeqCst);
                        advertised.lock().unwrap().to_string()
                    } else if path == "/keys.json" {
                        requested.fetch_add(1, Ordering::SeqCst);
                        served_keys.lock().unwrap().to_string()
                    } else {
                        panic!("Unexpected fixture path: {path}")
                    };
                    let _=write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2))
                }
                Err(e) => panic!("Loopback fixture accept failed: {e}"),
            }
        }
    });
    KeyServer {
        issuer,
        keys,
        requests,
        discovery_requests,
        discovery,
        stopped,
        worker: Some(worker),
    }
}
#[test]
fn oversized_hub_rpc_stops_before_oidc_authentication() {
    use crate::core::hub::{HubEngine, TestDirectory, TestEngine};
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let (issuer, _, key) = verifier(Algorithm::RS256);
    let now = crate::plugins::now_ms() / 1000;
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let sign = |aud| {
        let claims = json!({"iss":issuer.issuer,"aud":aud,"sub":"alice","iat":now,"exp":now+60});
        encode(&header, &claims, &key).unwrap()
    };
    let desktop = sign("client");
    let management = sign("api");
    let mut auth = HubAuth::new(
        "oidc",
        None,
        Some(issuer.issuer.clone()),
        Some("client".into()),
    )
    .unwrap();
    auth.set_mcp_config(Some("https://hub.example"), Some("api"))
        .unwrap();
    let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
    let engine = TestEngine(HubEngine::open_with_auth_mode(&dir, "oidc").unwrap());
    let hub = engine.start_server("127.0.0.1", 0, auth).unwrap();
    let request = |bearer: Option<&str>, framing: &str, body: &str, expected_status| {
        let mut stream = TcpStream::connect(hub.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            stream,
            "POST /v1/rpc HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n",
            hub.address
        )
        .unwrap();
        if let Some(token) = bearer {
            write!(stream, "Authorization: Bearer {token}\r\n").unwrap();
        }
        write!(stream, "{framing}\r\n\r\n{body}").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {expected_status} ")),
            "{response}"
        );
        response
    };
    let oversized = format!("Content-Length: {}", 8 * 1024 * 1024 + 1);
    for bearer in [None, Some(desktop.as_str()), Some(management.as_str())] {
        // No body bytes are sent: the declaration alone must settle admission.
        let response = request(bearer, &oversized, "", 413);
        assert!(response.contains("RPC body exceeds 8 MiB"), "{response}");
    }
    // This ingress does not admit chunked requests; rejection is also pre-auth.
    request(Some(&management), "Transfer-Encoding: chunked", "", 400);
    assert_eq!(issuer.discovery_requests.load(Ordering::SeqCst), 0);
    assert_eq!(issuer.requests.load(Ordering::SeqCst), 0);

    let body = r#"{"op":"account_info"}"#;
    let framing = format!("Content-Length: {}", body.len());
    request(None, &framing, body, 401);
    request(Some(&desktop), &framing, body, 200);
    let response = request(Some(&management), &framing, body, 403);
    assert!(
        response.contains("MCP audience is not authorized"),
        "{response}"
    );
    assert!(issuer.discovery_requests.load(Ordering::SeqCst) > 0);
    assert!(issuer.requests.load(Ordering::SeqCst) > 0);
}

#[test]
fn http_loopback_discovery_and_jwks_verify_real_signatures() {
    let (jwk, key) = key_material(Algorithm::RS256);
    let mut previous = jwk.clone();
    let mut modulus = URL_SAFE_NO_PAD.decode(jwk["n"].as_str().unwrap()).unwrap();
    modulus[30] ^= 1;
    previous["n"] = json!(URL_SAFE_NO_PAD.encode(modulus));
    let server = key_server(json!({"keys":[previous]}));
    let issuer = &server.issuer;
    let keys = &server.keys;
    let discovery = &server.discovery;
    let requests = &server.requests;
    let cooldown = Duration::from_millis(50);
    let lifetime = Duration::from_millis(400);
    let verifier = OidcVerifier::with_cache_policy(issuer, "client", lifetime, cooldown).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims =
        json!({"iss":issuer,"aud":"client","sub":"subject","iat":now,"exp":now+300,"nbf":now-1});
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let token = encode(&header, &claims, &key).unwrap();
    assert!(verifier
        .verify(&token)
        .unwrap_err()
        .starts_with("AUTHORIZATION_VIOLATION"));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    *keys.lock().unwrap() = json!({"keys":[jwk]});
    std::thread::sleep(cooldown);
    // Concurrent callers recover the rotated key with a single JWKS request.
    let before = requests.load(Ordering::SeqCst);
    let start = std::sync::Barrier::new(4);
    let deadline = Instant::now() + Duration::from_secs(3);
    std::thread::scope(|scope| {
        let callers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    verifier.verify_with_deadline(&token, HttpDeadline::uncancelled(deadline))
                })
            })
            .collect();
        for caller in callers {
            assert_eq!(
                caller.join().unwrap().unwrap().0["principal_id"],
                format!("oidc:{issuer}|subject")
            );
        }
    });
    assert_eq!(requests.load(Ordering::SeqCst), before + 1);
    std::thread::sleep(lifetime);
    verifier.verify(&token).unwrap();
    assert_eq!(
        requests.load(Ordering::SeqCst),
        3,
        "Known keys have a bounded cache lifetime"
    );
    keys.lock().unwrap()["keys"][0]["use"] = json!("enc");
    std::thread::sleep(cooldown);
    let mut parts: Vec<String> = token.split('.').map(String::from).collect();
    let mut signature = URL_SAFE_NO_PAD.decode(&parts[2]).unwrap();
    signature[0] ^= 1;
    parts[2] = URL_SAFE_NO_PAD.encode(signature);
    assert!(
        verifier
            .verify(&parts.join("."))
            .unwrap_err()
            .contains("not a verification key"),
        "Refreshed keys retain all algorithm and use checks"
    );
    keys.lock().unwrap()["keys"][0]["use"] = json!("sig");
    std::thread::sleep(lifetime);
    verifier.verify(&token).unwrap();
    assert!(verifier
        .verify(&parts.join("."))
        .unwrap_err()
        .starts_with("AUTHORIZATION_VIOLATION"));
    discovery.lock().unwrap()["jwks_uri"] = json!("http://id.example.com/keys.json");
    header.kid = Some("unknown-key".into());
    std::thread::sleep(cooldown);
    let error = verifier
        .verify(&encode(&header, &claims, &key).unwrap())
        .unwrap_err();
    assert!(error.contains("jwks_uri must use HTTPS"), "{error}");
    assert!(
        verifier.verify(&token).is_ok(),
        "a failed refresh must preserve cached keys"
    );
    assert!(verifier
        .verify(&encode(&header, &claims, &key).unwrap())
        .unwrap_err()
        .starts_with("AUTH_UNAVAILABLE"));
}

#[test]
fn token_headers_reject_access_tokens_and_unsupported_critical_extensions() {
    let (server, verifier, key) = verifier(Algorithm::RS256);
    let now = crate::plugins::now_ms() / 1000;
    let claims = json!({"iss":server.issuer,"aud":"client","sub":"alice","iat":now,"exp":now+60});
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    for header in [
        json!({"alg":"RS256","typ":"at+jwt"}),
        json!({"alg":"RS256","typ":"JWT","crit":["extension"],"extension":true}),
    ] {
        let message = format!("{}.{payload}", URL_SAFE_NO_PAD.encode(header.to_string()));
        let signature =
            jsonwebtoken::crypto::sign(message.as_bytes(), &key, Algorithm::RS256).unwrap();
        let error = verifier
            .verify(&format!("{message}.{signature}"))
            .unwrap_err();
        assert!(error.contains("unsupported JWT header"), "{error}");
    }
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
}

#[test]
fn same_kid_algorithm_rotation_refreshes_cached_keys() {
    let (rsa, rsa_key) = key_material(Algorithm::RS256);
    let (ec, ec_key) = key_material(Algorithm::ES256);
    let server = key_server(json!({"keys":[rsa]}));
    let verifier = OidcVerifier::with_cache_policy(
        &server.issuer,
        "client",
        Duration::from_secs(60),
        Duration::ZERO,
    )
    .unwrap();
    let now = crate::plugins::now_ms() / 1000;
    let claims = json!({"iss":server.issuer,"aud":"client","sub":"alice","iat":now,"exp":now+60});
    let signed = |alg, key| {
        let mut header = Header::new(alg);
        header.kid = Some("test-key".into());
        encode(&header, &claims, key).unwrap()
    };
    verifier
        .verify(&signed(Algorithm::RS256, &rsa_key))
        .unwrap();
    *server.keys.lock().unwrap() = json!({"keys":[ec]});
    verifier.verify(&signed(Algorithm::ES256, &ec_key)).unwrap();
    assert_eq!(server.requests.load(Ordering::SeqCst), 2);
}

#[test]
fn cooldown_with_expired_cache_reports_unavailability() {
    let (server, _, key) = verifier(Algorithm::RS256);
    let lifetime = Duration::from_millis(100);
    let verifier = OidcVerifier::with_cache_policy(
        &server.issuer,
        "client",
        lifetime,
        Duration::from_secs(60),
    )
    .unwrap();
    let now = crate::plugins::now_ms() / 1000;
    let claims = json!({"iss":server.issuer,"aud":"client","sub":"alice","iat":now,"exp":now+60});
    let token = encode(&Header::new(Algorithm::RS256), &claims, &key).unwrap();
    verifier.verify(&token).unwrap();
    std::thread::sleep(lifetime);
    assert!(verifier
        .verify(&token)
        .unwrap_err()
        .starts_with("AUTH_UNAVAILABLE:"));
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn discovery_requires_the_configured_issuer_before_fetching_keys() {
    let (server, _, key) = verifier(Algorithm::RS256);
    let jwt = encode(&Header::new(Algorithm::RS256), &json!({"iss":server.issuer,"sub":"alice","aud":"client","iat":crate::plugins::now_ms()/1000,"exp":crate::plugins::now_ms()/1000+60}), &key).unwrap();
    for issuer in [None, Some(json!("https://other.example.com"))] {
        let mut doc = server.discovery.lock().unwrap();
        doc.as_object_mut().unwrap().remove("issuer");
        if let Some(issuer) = issuer {
            doc["issuer"] = issuer;
        }
        drop(doc);
        assert!(OidcVerifier::new(&server.issuer, "client")
            .unwrap()
            .verify(&jwt)
            .unwrap_err()
            .contains("discovery issuer mismatch"));
        assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    }
}
#[test]
fn sse_does_not_start_for_a_token_admitted_only_by_validation_leeway() {
    use std::io::{Read, Write};
    let (issuer, verifier, key) = verifier(Algorithm::RS256);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let token = encode(
        &header,
        &json!({"iss":issuer.issuer,"aud":"client","sub":"subject","iat":now-1,"exp":now as f64-0.5}),
        &key,
    )
    .unwrap();
    assert!(
        verifier.verify(&token).is_ok(),
        "Clock leeway admits authentication, but must not extend SSE lifetime"
    );
    let auth = HubAuth {
        mcp_url: None,
        name: None,
        mode: "oidc".into(),
        redirect_port: None,
        token: None,
        verifier: Some(verifier),
    };
    let dir = std::env::temp_dir().join(format!(
        "cito-sse-expiry-{}",
        crate::support::random_uuid_v4()
    ));
    let engine = crate::core::hub::HubEngine::open(&dir).unwrap();
    let server = engine.start_server("127.0.0.1", 0, auth).unwrap();
    let mut stream = std::net::TcpStream::connect(server.address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        stream,
        "GET /v1/events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\r\n",
        server.address
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(
        response.is_empty(),
        "An expired stream must emit no frame: {response}"
    );
    server.shutdown();
    engine.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn sse_valid_token_stops_before_an_event_arrives_after_expiry() {
    use std::io::{BufRead, BufReader, Read, Write};
    let (issuer, verifier, key) = verifier(Algorithm::RS256);
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        + 1.0;
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let token = encode(
        &header,
        &json!({"iss":issuer.issuer,"aud":"client","sub":"subject","iat":crate::plugins::now_ms()/1000,"exp":expires}),
        &key,
    )
    .unwrap();
    let principal = verifier.verify(&token).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "cito-sse-transition-{}",
        crate::support::random_uuid_v4()
    ));
    let engine = crate::core::hub::HubEngine::open(&dir).unwrap();
    let server = engine
        .start_server(
            "127.0.0.1",
            0,
            HubAuth {
                mcp_url: None,
                name: None,
                mode: "oidc".into(),
                redirect_port: None,
                token: None,
                verifier: Some(verifier),
            },
        )
        .unwrap();
    let mut stream = std::net::TcpStream::connect(server.address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        stream,
        "GET /v1/events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\r\n",
        server.address
    )
    .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == ":ok\n" {
            break;
        }
    }
    line.clear();
    reader.read_line(&mut line).unwrap();
    let publish = |key: &str| {
        engine.rpc("kv_create", &json!({"key":key,"data":{"principal_id":principal["principal_id"],"harness":"fixture","session_id":key,"scope":"workspace","state":"ACTIVE","updated_at_ms":crate::plugins::now_ms()}}), Some(&principal)).unwrap()
    };
    publish("before-expiry");
    line.clear();
    reader.read_line(&mut line).unwrap();
    assert!(
        line.starts_with("data: ") && line.contains("before-expiry"),
        "{line}"
    );
    line.clear();
    reader.read_line(&mut line).unwrap();
    // The fractional token lifetime is the test's short, explicit timing input.
    let remaining = (expires
        - std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64())
    .max(0.0);
    std::thread::sleep(Duration::from_secs_f64(remaining) + Duration::from_millis(20));
    publish("after-expiry");
    let mut trailing = String::new();
    reader.read_to_string(&mut trailing).unwrap();
    server.shutdown();
    engine.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(
        trailing.is_empty(),
        "No event or keepalive may cross token expiry: {trailing}"
    );
}
#[test]
fn caller_deadline_bounds_cache_wait_and_cached_verification() {
    let (server, v, key) = verifier(Algorithm::RS256);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims =
        json!({"iss":server.issuer,"aud":"client","sub":"subject","iat":now,"exp":now+300});
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let token = encode(&header, &claims, &key).unwrap();
    assert!(v
        .verify_with_deadline(
            &token,
            HttpDeadline::uncancelled(Instant::now() + Duration::from_secs(1))
        )
        .is_ok());
    assert!(v
        .verify_with_deadline(
            &token,
            HttpDeadline::uncancelled(Instant::now() - Duration::from_millis(1))
        )
        .unwrap_err()
        .starts_with("OIDC_LOGIN_TIMEOUT"));
    let v = OidcVerifier::new(&server.issuer, "client").unwrap();
    let keys = server.keys.lock().unwrap();
    let requests = server.requests.load(Ordering::SeqCst);
    std::thread::scope(|scope| {
        let refresh = scope.spawn(|| v.verify(&token));
        let start = Instant::now();
        while server.requests.load(Ordering::SeqCst) == requests {
            assert!(start.elapsed() < Duration::from_secs(1));
            std::thread::yield_now();
        }
        let result = v.verify_with_deadline(
            &token,
            HttpDeadline::uncancelled(Instant::now() + Duration::from_millis(50)),
        );
        drop(keys);
        assert!(result.unwrap_err().starts_with("OIDC_LOGIN_TIMEOUT"));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(refresh.join().unwrap().is_ok());
    });
}
#[test]
fn token_time_boundaries_match_jose_clock_tolerance() {
    assert!(validate_token_times(&json!({"exp":971,"nbf":1030}), 1000).is_ok());
    assert!(validate_token_times(&json!({"exp":970}), 1000).is_err());
    assert!(validate_token_times(&json!({"exp":970.5}), 1000).is_ok());
    assert!(validate_token_times(&json!({"exp":1100,"nbf":1030.5}), 1000).is_err());
    assert!(validate_token_times(&json!({"exp":"1100"}), 1000).is_err());
    assert!(validate_token_times(&json!({"exp":1100,"nbf":"1000"}), 1000).is_err());
}
