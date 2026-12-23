//! Signatures must equal the ones Postman's own code produces. See `tests/conformance`.

use aws_lc_rs::signature::{self, KeyPair, UnparsedPublicKey};
use base64::{prelude::BASE64_URL_SAFE_NO_PAD, Engine};
use harkara_auth::{ntlm, respond, sign, sign_at, Signable};
use harkara_model::{url::Url, Auth, KeyValue};
use serde_json::{json, Value};

const RSA: &str = include_str!("../../../tests/golden/test-rsa.pem");
const EC: &str = include_str!("../../../tests/golden/test-ec.pem");

fn request(r: &Value) -> Signable<'_> {
    let pairs = |v: &Value| -> Vec<KeyValue> {
        let list = v
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["disabled"] != true);
        list.map(|p| KeyValue::new(p["key"].as_str().unwrap(), p["value"].as_str().unwrap()))
            .collect()
    };
    let body: &[u8] = match r["body"]["mode"].as_str() {
        Some("raw") => r["body"]["raw"].as_str().unwrap().as_bytes(),
        Some(_) => b"b=x%20y%26z&a=it%27s",
        None => b"",
    };
    Signable {
        method: r["method"].as_str().unwrap(),
        url: Url::parse(r["url"].as_str().unwrap()),
        headers: pairs(&r["header"]),
        body: Some(body),
        form: r["body"]["urlencoded"]
            .is_array()
            .then(|| pairs(&r["body"]["urlencoded"])),
        raw_url: false,
    }
}

fn get() -> Value {
    json!({"method": "GET", "url": "http://h/a?b=1"})
}
fn header(r: &Signable, name: &str) -> String {
    r.headers
        .iter()
        .find(|h| h.key == name)
        .map(|h| h.value.clone())
        .unwrap_or_default()
}

#[test]
fn signatures_match_postman() {
    let file: Value =
        serde_json::from_str(include_str!("../../../tests/golden/auth-vectors.json")).unwrap();
    let mut wrong = vec![];
    for case in file["cases"].as_array().unwrap() {
        let mut params = case["params"].as_object().unwrap().clone();
        if params.get("privateKey").is_some() {
            params.insert("privateKey".into(), json!(RSA));
        }
        let auth = Auth {
            kind: case["type"].as_str().unwrap().into(),
            params,
        };
        let mut r = request(&file["requests"][case["request"].as_str().unwrap()]);
        let result = sign_at(&auth, &mut r, file["now"].as_u64().unwrap());
        let pairs = |l: &[KeyValue]| l.iter().map(|h| json!([h.key, h.value])).collect::<Value>();
        let got = json!([
            pairs(&r.headers),
            r.url.to_wire(false).href,
            r.form.as_deref().map(pairs)
        ]);
        let want = json!([
            case["headers"],
            Url::parse(case["url"].as_str().unwrap())
                .to_wire(false)
                .href,
            case["form"]
        ]);
        if result.is_err() || got != want {
            wrong.push(format!(
                "{} {} {:?}\n  got  {got}\n  want {want}",
                case["type"], case["request"], case["params"]
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(6)].join("\n")
    );
}

#[test]
fn randomized_jwt_signatures_verify() {
    let ec =
        signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &pem(EC))
            .unwrap();
    let rsa = signature::RsaKeyPair::from_pkcs8(&pem(RSA)).unwrap();
    let check = |alg: &str,
                 key: &str,
                 verifier: &'static dyn signature::VerificationAlgorithm,
                 public: &[u8]| {
        let auth = Auth::new(
            "jwt",
            &[("algorithm", alg), ("payload", "{}"), ("privateKey", key)],
        );
        let value = get();
        let mut r = request(&value);
        sign(&auth, &mut r).unwrap();
        let token = header(&r, "Authorization").replace("Bearer ", "");
        let (message, sig) = token.rsplit_once('.').unwrap();
        let sig = BASE64_URL_SAFE_NO_PAD.decode(sig).unwrap();
        UnparsedPublicKey::new(verifier, public)
            .verify(message.as_bytes(), &sig)
            .expect(alg);
    };
    check(
        "ES256",
        EC,
        &signature::ECDSA_P256_SHA256_FIXED,
        ec.public_key().as_ref(),
    );
    check(
        "PS256",
        RSA,
        &signature::RSA_PSS_2048_8192_SHA256,
        rsa.public_key().as_ref(),
    );
    check(
        "PS512",
        RSA,
        &signature::RSA_PSS_2048_8192_SHA512,
        rsa.public_key().as_ref(),
    );
}

fn pem(text: &str) -> Vec<u8> {
    let body: String = text.lines().filter(|l| !l.starts_with('-')).collect();
    base64::prelude::BASE64_STANDARD.decode(body).unwrap()
}

#[test]
fn bad_keys_and_algorithms_are_errors_not_panics() {
    for (kind, params) in [
        ("jwt", vec![("algorithm", "none")]),
        ("jwt", vec![("algorithm", "HS256")]),
        (
            "jwt",
            vec![
                ("algorithm", "HS256"),
                ("secret", "s"),
                ("payload", "not json"),
            ],
        ),
        (
            "jwt",
            vec![("algorithm", "RS256"), ("privateKey", "garbage")],
        ),
        ("asap", vec![("kid", "k")]),
        (
            "digest",
            vec![
                ("username", "u"),
                ("realm", "r"),
                ("nonce", "n"),
                ("algorithm", "ROT13"),
            ],
        ),
        (
            "hawk",
            vec![("authId", "i"), ("authKey", "k"), ("algorithm", "md5")],
        ),
        (
            "oauth1",
            vec![
                ("consumerKey", "c"),
                ("consumerSecret", "s"),
                ("signatureMethod", "HMAC-MD5"),
            ],
        ),
        ("unknown", vec![]),
    ] {
        let value = get();
        let mut r = request(&value);
        assert!(
            sign(&Auth::new(kind, &params), &mut r).is_err(),
            "{kind} {params:?}"
        );
    }
}

#[test]
fn asap_accepts_a_key_in_a_data_uri() {
    let key: String = RSA.lines().filter(|l| !l.starts_with('-')).collect();
    let uri = format!("data:application/pkcs8;kid=team%2Fkey;base64,{key}");
    let params = [
        ("kid", "team/key"),
        ("iss", "i"),
        ("aud", "a"),
        ("privateKey", uri.as_str()),
    ];
    let value = get();
    let mut r = request(&value);
    sign(&Auth::new("asap", &params), &mut r).unwrap();
    assert!(header(&r, "Authorization").starts_with("Bearer ey"));
    let wrong = [("kid", "other"), params[1], params[2], params[3]];
    assert!(sign(&Auth::new("asap", &wrong), &mut r).is_err());
}

#[test]
fn digest_answers_one_challenge() {
    let mut auth = Auth::new("digest", &[("username", "u"), ("password", "p")]);
    let challenge = vec![(
        "WWW-Authenticate".to_string(),
        r#"Digest realm="R", nonce="N", qop="auth,auth-int", opaque="O""#.to_string(),
    )];
    let value = get();
    let mut r = request(&value);
    sign(&auth, &mut r).unwrap();
    assert_eq!(
        header(&r, "Authorization"),
        "",
        "nothing to sign before the challenge"
    );
    assert!(!respond(&mut auth, 200, &[]).unwrap());
    assert!(respond(&mut auth, 401, &challenge).unwrap());
    sign(&auth, &mut r).unwrap();
    let h = header(&r, "Authorization");
    assert!(
        h.contains(r#"realm="R", nonce="N", uri="/a?b=1""#) && h.contains("qop=auth, nc=00000001"),
        "{h}"
    );
    assert!(
        !respond(&mut auth, 401, &challenge).unwrap(),
        "a wrong password must not loop"
    );
}

#[test]
fn ntlm_messages_match_the_reference() {
    let v: Value =
        serde_json::from_str(include_str!("../../../tests/golden/ntlm-vectors.json")).unwrap();
    let s = |v: &Value| v.as_str().unwrap().to_owned();
    for t in v["type1"].as_array().unwrap() {
        assert_eq!(
            ntlm::negotiate(&s(&t["domain"]), &s(&t["workstation"])),
            s(&t["message"])
        );
    }
    let user = ntlm::User {
        domain: "Dom".into(),
        workstation: "ws".into(),
        name: "User".into(),
        password: "Pässword".into(),
    };
    for t in v["type3"].as_array().unwrap() {
        let got = ntlm::authenticate(
            &s(&t["challenge"]),
            &user,
            [0x80; 8],
            v["now"].as_u64().unwrap() * 1000,
        );
        assert_eq!(got.unwrap(), s(&t["message"]));
    }
    for bad in ["NTLM", "NTLM !!", "NTLM TlRMTVNTUAACAAAA", "Basic x"] {
        assert!(ntlm::authenticate(bad, &user, [0; 8], 0).is_err(), "{bad}");
    }
}

#[test]
fn ntlm_takes_three_requests() {
    let mut auth = Auth::new("ntlm", &[("username", "DOM\\user"), ("password", "p")]);
    let value = get();
    let mut r = request(&value);
    let reply = |v: &str| vec![("www-authenticate".to_string(), v.to_string())];
    sign(&auth, &mut r).unwrap();
    assert_eq!(header(&r, "Authorization"), "");
    assert!(respond(&mut auth, 401, &reply("NTLM")).unwrap());
    sign(&auth, &mut r).unwrap();
    assert!(header(&r, "Authorization").starts_with("NTLM TlRMTVNTUAAB"));
    let file: Value =
        serde_json::from_str(include_str!("../../../tests/golden/ntlm-vectors.json")).unwrap();
    assert!(respond(
        &mut auth,
        401,
        &reply(file["type3"][0]["challenge"].as_str().unwrap())
    )
    .unwrap());
    sign(&auth, &mut r).unwrap();
    assert!(header(&r, "Authorization").starts_with("NTLM TlRMTVNTUAAD"));
    assert!(!respond(&mut auth, 401, &reply("NTLM")).unwrap());
}
