//! The bearer token of where the workload runs, for the two clouds whose storage takes one: what
//! their SDKs call application default credentials and the default credential, as much of them as
//! a workload needs.
//!
//! # Google Cloud Storage
//!
//! 1. **`GOOGLE_APPLICATION_CREDENTIALS`**, a file of one of three kinds: a service account's key,
//!    a federated workload's configuration (`external_account`, with its token in a file), or a
//!    person's own (`authorized_user`).
//! 2. **What `gcloud auth application-default login` left** in the home directory: a laptop.
//! 3. **The metadata server**: GKE's workload identity, Cloud Run, a virtual machine.
//!
//! # Azure Blob Storage
//!
//! 1. **Workload identity**: the token in `AZURE_FEDERATED_TOKEN_FILE`, exchanged for the
//!    application `AZURE_CLIENT_ID` in `AZURE_TENANT_ID`. What AKS sets for such a pod.
//! 2. **A client's secret**: the same two with `AZURE_CLIENT_SECRET`.
//! 3. **The platform's endpoint**: `IDENTITY_ENDPOINT` and `IDENTITY_HEADER`, on Container Apps and
//!    App Service.
//! 4. **Instance metadata**: a virtual machine's or an AKS node's managed identity, the one
//!    `AZURE_CLIENT_ID` names when there are several.
//!
//! As with [AWS's](super::credentials), the first that is set up is the one used and its failure
//! is the request's; one lookup serves the process; files are read again each time; and a failure
//! names each place looked in and never a value.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::prelude::{Engine as _, BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use serde_json::Value;
use ureq::http::Method;

use super::credentials::{
    exchange, none, one_token, refused, secret_file, whole_file, Environment, Passed,
};
use super::kept::{Failure, Held, Kept, Kind, RETRY_AFTER};
use super::sigv4::canonical_query;
use crate::http::{is_loopback, redact};
use crate::text::{capped, SHOWN_MESSAGE};

/// How long a token endpoint, public or beside this process, has to answer.
const TIMEOUT: Duration = Duration::from_secs(10);

/// How long a metadata service has. Longer than AWS's: a new pod's first token on GKE may take
/// seconds, while its service account is looked up.
const METADATA_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a token that does not say when it expires is held.
const UNDATED: Duration = Duration::from_secs(5 * 60);

/// What a Google token is asked to be good for: objects, and nothing of who may read them. What
/// it can do is what its account may, which for reading is a role that only reads.
const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_write";

const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// What an Azure token is for: Blob Storage, any account's in any cloud.
const AZURE_RESOURCE: &str = "https://storage.azure.com/";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cloud {
    Google,
    Azure,
}

/// One place a token may come from, asked.
type Provider<'a> = &'a dyn Fn() -> Result<Held<String>, Passed>;

/// The tokens of where this process runs, from one cloud. See the module's documentation.
pub(super) struct Tokens {
    cloud: Cloud,
    environment: Environment,
    /// The metadata service's origin.
    metadata: String,
    kept: Kept<String>,
}

/// Nothing of what is held.
impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Tokens({:?})", self.cloud)
    }
}

impl Tokens {
    /// The one every Google source in this process shares.
    pub(super) fn of_google() -> Arc<Tokens> {
        static SHARED: OnceLock<Arc<Tokens>> = OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| {
            // What Google's own libraries read, for a metadata server somewhere else.
            let metadata = std::env::var("GCE_METADATA_HOST")
                .ok()
                .filter(|host| !host.trim().is_empty())
                .unwrap_or_else(|| "metadata.google.internal".to_string());
            Arc::new(Tokens::looking_in(
                Cloud::Google,
                Box::new(|name| std::env::var(name).ok()),
                format!("http://{}", metadata.trim()),
                RETRY_AFTER,
            ))
        }))
    }

    /// The one every Azure source in this process shares.
    pub(super) fn of_azure() -> Arc<Tokens> {
        static SHARED: OnceLock<Arc<Tokens>> = OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| {
            Arc::new(Tokens::looking_in(
                Cloud::Azure,
                Box::new(|name| std::env::var(name).ok()),
                "http://169.254.169.254".to_string(),
                RETRY_AFTER,
            ))
        }))
    }

    fn looking_in(
        cloud: Cloud,
        environment: Environment,
        metadata: String,
        retry_after: Duration,
    ) -> Tokens {
        Tokens {
            cloud,
            environment,
            metadata,
            kept: Kept::retrying_after(retry_after),
        }
    }

    /// The token to send a request with now.
    pub(super) fn token(&self) -> Result<String, Failure> {
        self.kept.get(|| self.find())
    }

    /// Ask each provider until one is set up here.
    fn find(&self) -> Result<Held<String>, Failure> {
        let google: [(&str, Provider<'_>); 3] = [
            ("the credentials file", &|| self.google_file()),
            ("gcloud's own", &|| self.gcloud()),
            ("the metadata server", &|| self.google_metadata()),
        ];
        let azure: [(&str, Provider<'_>); 4] = [
            ("workload identity", &|| self.azure_federated()),
            ("a client's secret", &|| self.azure_secret()),
            ("the platform's endpoint", &|| self.azure_platform()),
            ("instance metadata", &|| self.azure_metadata()),
        ];
        let providers: &[(&str, Provider<'_>)] = match self.cloud {
            Cloud::Google => &google,
            Cloud::Azure => &azure,
        };
        let mut tried = Vec::new();
        for (name, ask) in providers {
            match ask() {
                Ok(held) => return Ok(held),
                Err(Passed::Absent(why)) => tried.push(format!("{name}: {why}")),
                Err(Passed::Failed(kind, why)) => {
                    tried.push(format!("{name}: {why}"));
                    return Err(none(kind, &tried));
                }
            }
        }
        Err(none(Kind::Misconfigured, &tried))
    }

    /// A variable's value, or `None` when it is not set or is empty.
    fn variable(&self, name: &str) -> Option<String> {
        (self.environment)(name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// A variable that another one, which is set, needs.
    fn needed(&self, name: &str, by: &str) -> Result<String, Passed> {
        self.variable(name)
            .ok_or_else(|| misconfigured(format!("`{by}` is set and `{name}` is not")))
    }

    // -- Google ---------------------------------------------------------------------------------

    fn google_file(&self) -> Result<Held<String>, Passed> {
        const FILE: &str = "GOOGLE_APPLICATION_CREDENTIALS";
        let path = self
            .variable(FILE)
            .ok_or_else(|| Passed::Absent(format!("`{FILE}` is not set")))?;
        let text = std::fs::read(&path)
            .map_err(|e| misconfigured(format!("the file `{FILE}` names: {e}")))?;
        self.google_credentials(&format!("the file `{FILE}` names"), &text)
    }

    fn gcloud(&self) -> Result<Held<String>, Passed> {
        const NAME: &str = "application_default_credentials.json";
        let path = match (self.variable("CLOUDSDK_CONFIG"), self.variable("HOME")) {
            (Some(directory), _) => format!("{directory}/{NAME}"),
            (None, Some(home)) => format!("{home}/.config/gcloud/{NAME}"),
            (None, None) => return Err(Passed::Absent("there is no home directory".to_string())),
        };
        match std::fs::read(&path) {
            Ok(text) => self.google_credentials(&format!("`{NAME}`"), &text),
            // One that may not be read is as good as not there: a container's user often may not
            // read the home directory it was given.
            Err(_) => Err(Passed::Absent(format!("there is no `{NAME}`"))),
        }
    }

    /// The token a credentials file is good for, by its `type`.
    fn google_credentials(&self, what: &str, text: &[u8]) -> Result<Held<String>, Passed> {
        // Not what the parser says, which may show what the file holds.
        let file: Value = serde_json::from_slice(text)
            .map_err(|_| misconfigured(format!("{what} does not hold JSON")))?;
        let field = |name: &str| {
            file.get(name)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| misconfigured(format!("{what} has no `{name}`")))
        };
        match field("type")? {
            "service_account" => {
                let url = secure(
                    file.get("token_uri")
                        .and_then(Value::as_str)
                        .unwrap_or(GOOGLE_TOKEN_URL),
                )?;
                let assertion = signed_claim(
                    field("client_email")?,
                    file.get("private_key_id").and_then(Value::as_str),
                    field("private_key")?,
                    url,
                )
                .map_err(|why| misconfigured(format!("{what}: {why}")))?;
                form(
                    url,
                    &[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                        ("assertion", &assertion),
                    ],
                )
            }
            "authorized_user" => form(
                secure(
                    file.get("token_uri")
                        .and_then(Value::as_str)
                        .unwrap_or(GOOGLE_TOKEN_URL),
                )?,
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", field("client_id")?),
                    ("client_secret", field("client_secret")?),
                    ("refresh_token", field("refresh_token")?),
                ],
            ),
            "external_account" => self.google_federated(what, &file),
            kind => Err(misconfigured(format!(
                "{what} is of the type `{}`, and dagpane reads `service_account`, \
                 `external_account` and `authorized_user`",
                crate::text::shown(kind)
            ))),
        }
    }

    /// Another provider's token, exchanged at Google's STS, and then for a service account's when
    /// the file names one.
    fn google_federated(&self, what: &str, file: &Value) -> Result<Held<String>, Passed> {
        let field = |name: &str| {
            file.get(name)
                .and_then(Value::as_str)
                .ok_or_else(|| misconfigured(format!("{what} has no `{name}`")))
        };
        let source = file.get("credential_source").unwrap_or(&Value::Null);
        let path = source.get("file").and_then(Value::as_str).ok_or_else(|| {
            misconfigured(format!(
                "{what} takes its token from something other than a file, which is the one way \
                 dagpane reads"
            ))
        })?;
        const FILE: &str = "credential_source.file";
        let mut subject = whole_file(FILE, path)?;
        let format = source.get("format").unwrap_or(&Value::Null);
        if format.get("type").and_then(Value::as_str) == Some("json") {
            let name = format
                .get("subject_token_field_name")
                .and_then(Value::as_str)
                .unwrap_or("access_token");
            subject = serde_json::from_str::<Value>(&subject)
                .ok()
                .and_then(|v| v.get(name)?.as_str().map(str::to_string))
                .ok_or_else(|| misconfigured(format!("the token file {what} names has none")))?;
        }
        let subject = one_token(FILE, &subject)?;
        let impersonated = file
            .get("service_account_impersonation_url")
            .and_then(Value::as_str);
        let scope = match impersonated {
            // What asking for another account's token takes; that token is held to the scope.
            Some(_) => "https://www.googleapis.com/auth/cloud-platform",
            None => GOOGLE_SCOPE,
        };
        let given = form(
            secure(field("token_url")?)?,
            &[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("audience", field("audience")?),
                ("scope", scope),
                (
                    "requested_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
                ("subject_token_type", field("subject_token_type")?),
                ("subject_token", &subject),
            ],
        )?;
        let Some(url) = impersonated else {
            return Ok(given);
        };
        let body = serde_json::json!({ "scope": [GOOGLE_SCOPE] }).to_string();
        ask(
            Method::POST,
            secure(url)?,
            &[
                ("content-type", "application/json"),
                ("authorization", &format!("Bearer {}", given.what)),
            ],
            Some(&body),
            TIMEOUT,
        )
    }

    fn google_metadata(&self) -> Result<Held<String>, Passed> {
        ask(
            Method::GET,
            &format!(
                "{}/computeMetadata/v1/instance/service-accounts/default/token",
                self.metadata
            ),
            &[("metadata-flavor", "Google")],
            None,
            METADATA_TIMEOUT,
        )
    }

    // -- Azure ----------------------------------------------------------------------------------

    fn azure_federated(&self) -> Result<Held<String>, Passed> {
        const FILE: &str = "AZURE_FEDERATED_TOKEN_FILE";
        let path = self
            .variable(FILE)
            .ok_or_else(|| Passed::Absent(format!("`{FILE}` is not set")))?;
        let assertion = secret_file(FILE, &path)?;
        self.azure_client(
            FILE,
            &[
                (
                    "client_assertion_type",
                    "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                ),
                ("client_assertion", &assertion),
            ],
        )
    }

    fn azure_secret(&self) -> Result<Held<String>, Passed> {
        const SECRET: &str = "AZURE_CLIENT_SECRET";
        let secret = self
            .variable(SECRET)
            .ok_or_else(|| Passed::Absent(format!("`{SECRET}` is not set")))?;
        self.azure_client(SECRET, &[("client_secret", &secret)])
    }

    /// The token of the application two variables name, which `proof` says this is.
    fn azure_client(&self, by: &str, proof: &[(&str, &str)]) -> Result<Held<String>, Passed> {
        let tenant = self.needed("AZURE_TENANT_ID", by)?;
        let client = self.needed("AZURE_CLIENT_ID", by)?;
        if !tenant
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        {
            return Err(misconfigured("`AZURE_TENANT_ID` is not a tenant".into()));
        }
        let authority = self
            .variable("AZURE_AUTHORITY_HOST")
            .unwrap_or_else(|| "https://login.microsoftonline.com".to_string());
        let url = format!(
            "{}/{tenant}/oauth2/v2.0/token",
            authority.trim_end_matches('/')
        );
        let scope = format!("{AZURE_RESOURCE}.default");
        let mut fields = vec![
            ("grant_type", "client_credentials"),
            ("client_id", client.as_str()),
            ("scope", scope.as_str()),
        ];
        fields.extend_from_slice(proof);
        form(secure(&url)?, &fields)
    }

    fn azure_platform(&self) -> Result<Held<String>, Passed> {
        const ENDPOINT: &str = "IDENTITY_ENDPOINT";
        let endpoint = self
            .variable(ENDPOINT)
            .ok_or_else(|| Passed::Absent(format!("`{ENDPOINT}` is not set")))?;
        let header = self.needed("IDENTITY_HEADER", ENDPOINT)?;
        self.azure_identity(
            &endpoint,
            "2019-08-01",
            ("x-identity-header", &header),
            TIMEOUT,
        )
    }

    fn azure_metadata(&self) -> Result<Held<String>, Passed> {
        self.azure_identity(
            &format!("{}/metadata/identity/oauth2/token", self.metadata),
            "2018-02-01",
            ("metadata", "true"),
            METADATA_TIMEOUT,
        )
    }

    /// A managed identity's token: the one `AZURE_CLIENT_ID` names, or the only one.
    fn azure_identity(
        &self,
        endpoint: &str,
        version: &str,
        header: (&str, &str),
        timeout: Duration,
    ) -> Result<Held<String>, Passed> {
        let client = self.variable("AZURE_CLIENT_ID");
        let mut query = vec![("api-version", version), ("resource", AZURE_RESOURCE)];
        query.extend(client.as_deref().map(|id| ("client_id", id)));
        ask(
            Method::GET,
            &format!("{endpoint}?{}", canonical_query(&query)),
            &[header],
            None,
            timeout,
        )
    }
}

fn misconfigured(why: String) -> Passed {
    Passed::Failed(Kind::Misconfigured, why)
}

/// `url`, if a secret may be sent to it.
fn secure(url: &str) -> Result<&str, Passed> {
    if url.starts_with("https://") || (url.starts_with("http://") && is_loopback(url)) {
        return Ok(url);
    }
    Err(misconfigured(format!(
        "{} is where a token would be asked for, and that is done only over https",
        capped(&redact(url), SHOWN_MESSAGE)
    )))
}

/// What a service account signs to say it is itself: a claim good for an hour.
fn signed_claim(
    email: &str,
    key_id: Option<&str>,
    key: &str,
    audience: &str,
) -> Result<String, &'static str> {
    const UNREADABLE: &str = "its `private_key` is not an RSA key in PKCS #8";
    let pem: String = key
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = BASE64_STANDARD.decode(pem).map_err(|_| UNREADABLE)?;
    let key = ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|_| UNREADABLE)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut header = serde_json::json!({ "alg": "RS256", "typ": "JWT" });
    if let Some(id) = key_id {
        header["kid"] = id.into();
    }
    let claim = serde_json::json!({
        "iss": email,
        "scope": GOOGLE_SCOPE,
        "aud": audience,
        "iat": now,
        "exp": now + 3600,
    });
    let part = |v: &Value| BASE64_URL_SAFE_NO_PAD.encode(v.to_string());
    let signed = format!("{}.{}", part(&header), part(&claim));
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &ring::signature::RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        signed.as_bytes(),
        &mut signature,
    )
    .map_err(|_| "its `private_key` could not sign")?;
    Ok(format!(
        "{signed}.{}",
        BASE64_URL_SAFE_NO_PAD.encode(signature)
    ))
}

/// Ask for a token with a form. Every secret is in the body, so in no URL a proxy might log.
fn form(url: &str, fields: &[(&str, &str)]) -> Result<Held<String>, Passed> {
    ask(
        Method::POST,
        url,
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(&canonical_query(fields)),
        TIMEOUT,
    )
}

/// Ask for a token, and read the answer.
fn ask(
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<Held<String>, Passed> {
    let shown = redact(url);
    let shown = shown.split('?').next().unwrap_or_default();
    let (status, body) = exchange(method, url, headers, body, timeout)
        .map_err(|why| Passed::Failed(Kind::Later, format!("{shown}: {why}")))?;
    let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
    if status != 200 {
        // OAuth's two fields, or the object Google's other services answer with.
        let error = answer.get("error").unwrap_or(&Value::Null);
        let text = |v: &Value, name: &str| v.get(name)?.as_str().map(str::to_string);
        let code = error.as_str().map(str::to_string).or(text(error, "status"));
        let message = text(&answer, "error_description").or(text(error, "message"));
        return Err(refused(shown, status, code.as_deref(), message.as_deref()));
    }
    let unreadable = |why: &str| Passed::Failed(Kind::Refused, format!("{shown}: {why}"));
    let token = ["access_token", "accessToken"]
        .iter()
        .find_map(|name| answer.get(name)?.as_str())
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| unreadable("the answer has no token"))?;
    // Azure's two endpoints say when in seconds since 1970, and one of them writes it as text.
    let seconds = |name: &str| {
        let value = answer.get(name)?;
        value.as_u64().or_else(|| value.as_str()?.parse().ok())
    };
    let until = if let Some(left) = seconds("expires_in") {
        SystemTime::now().checked_add(Duration::from_secs(left))
    } else if let Some(at) = seconds("expires_on") {
        UNIX_EPOCH.checked_add(Duration::from_secs(at))
    } else if let Some(at) = answer.get("expireTime").and_then(Value::as_str) {
        crate::calendar::unix_ms(at).map(|ms| UNIX_EPOCH + Duration::from_millis(ms))
    } else {
        Some(SystemTime::now() + UNDATED)
    };
    let held = Held {
        what: token.to_string(),
        until: until.ok_or_else(|| unreadable("when its token expires cannot be read"))?,
    };
    if !held.outlasts(Duration::ZERO) {
        return Err(unreadable(
            "the token given had expired already; check this machine's clock",
        ));
    }
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::super::credentials::tests::{ending_in, nobody, Asked, Server};
    use super::*;
    use std::collections::HashMap;

    fn tokens(cloud: Cloud, metadata: &str, set: &[(&str, &str)]) -> Tokens {
        let set: HashMap<String, String> = set
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Tokens::looking_in(
            cloud,
            Box::new(move |name| set.get(name).cloned()),
            metadata.to_string(),
            RETRY_AFTER,
        )
    }

    fn given(token: &str) -> impl Fn(&Asked) -> (u16, String) + Send + 'static {
        let body = format!(r#"{{"access_token":"{token}","expires_in":3600}}"#);
        move |_| (200, body.clone())
    }

    /// The fields of a form, or of a query.
    fn fields(text: &str) -> HashMap<String, String> {
        text.split('&')
            .filter_map(|pair| {
                let (name, value) = pair.split_once('=')?;
                let value = super::super::listing::percent_decode(value).unwrap();
                Some((name.to_string(), value))
            })
            .collect()
    }

    #[test]
    fn a_pod_on_gke_asks_the_metadata_server_once() {
        let server = Server::start(given("ya29.pod"));
        let tokens = tokens(Cloud::Google, &server.url, &[("HOME", "/nowhere")]);
        for _ in 0..3 {
            assert_eq!(tokens.token().unwrap(), "ya29.pod");
        }
        let asked = server.asked();
        assert_eq!(asked.len(), 1);
        assert_eq!(
            asked[0].line,
            "GET /computeMetadata/v1/instance/service-accounts/default/token"
        );
        assert_eq!(asked[0].headers["metadata-flavor"], "Google");
    }

    /// A key made for the test by `openssl`, so that none is in the repository.
    #[test]
    fn a_service_accounts_key_signs_the_claim_that_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let pem = dir.path().join("k.pem");
        let made = std::process::Command::new("openssl")
            .args(["genpkey", "-quiet", "-algorithm", "RSA", "-pkeyopt"])
            .args(["rsa_keygen_bits:2048", "-out"])
            .arg(&pem)
            .status();
        if !made.is_ok_and(|status| status.success()) {
            eprintln!("SKIPPED: there is no openssl here to make a key with");
            return;
        }
        let pem = std::fs::read_to_string(pem).unwrap();
        let server = Server::start(given("ya29.key"));
        let file = dir.path().join("key.json");
        let key = serde_json::json!({
            "type": "service_account",
            "client_email": "dash@acme.iam.gserviceaccount.com",
            "private_key_id": "k1",
            "private_key": pem,
            "token_uri": format!("{}/token", server.url),
        });
        std::fs::write(&file, key.to_string()).unwrap();
        let tokens = tokens(
            Cloud::Google,
            &nobody(),
            &[("GOOGLE_APPLICATION_CREDENTIALS", file.to_str().unwrap())],
        );
        assert_eq!(tokens.token().unwrap(), "ya29.key");
        let form = fields(&server.asked()[0].body);
        assert_eq!(
            form["grant_type"],
            "urn:ietf:params:oauth:grant-type:jwt-bearer"
        );
        let (signed, signature) = form["assertion"].rsplit_once('.').unwrap();
        let (header, claim) = signed.split_once('.').unwrap();
        let read = |part: &str| -> Value {
            serde_json::from_slice(&BASE64_URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
        };
        assert_eq!(read(header)["kid"], "k1");
        let claim = read(claim);
        assert_eq!(claim["iss"], "dash@acme.iam.gserviceaccount.com");
        assert_eq!(claim["aud"], format!("{}/token", server.url));
        assert_eq!(claim["scope"], GOOGLE_SCOPE);
        // Signed with the key, as its public half says.
        let der: String = pem.lines().filter(|l| !l.starts_with('-')).collect();
        let pair =
            ring::signature::RsaKeyPair::from_pkcs8(&BASE64_STANDARD.decode(der).unwrap()).unwrap();
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            ring::signature::KeyPair::public_key(&pair).as_ref(),
        )
        .verify(
            signed.as_bytes(),
            &BASE64_URL_SAFE_NO_PAD.decode(signature).unwrap(),
        )
        .unwrap();
    }

    /// A workload somewhere else, whose token Google exchanges for its own, and that for the
    /// service account's.
    #[test]
    fn a_federated_workload_is_exchanged_and_then_impersonates() {
        let until = ending_in(3600);
        let server = Server::start(move |asked| {
            (
                200,
                match asked.line.as_str() {
                    "POST /sts" => r#"{"access_token":"federated","expires_in":3600}"#.to_string(),
                    _ => format!(r#"{{"accessToken":"ya29.sa","expireTime":"{until}"}}"#),
                },
            )
        });
        let dir = tempfile::tempdir().unwrap();
        let (token, file) = (dir.path().join("token"), dir.path().join("config.json"));
        std::fs::write(&token, "pod-token\n").unwrap();
        let config = serde_json::json!({
            "type": "external_account",
            "audience": "//iam.googleapis.com/projects/1/x",
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
            "token_url": format!("{}/sts", server.url),
            "service_account_impersonation_url": format!("{}/sa:generateAccessToken", server.url),
            "credential_source": { "file": token },
        });
        std::fs::write(&file, config.to_string()).unwrap();
        let tokens = tokens(
            Cloud::Google,
            &nobody(),
            &[("GOOGLE_APPLICATION_CREDENTIALS", file.to_str().unwrap())],
        );
        assert_eq!(tokens.token().unwrap(), "ya29.sa");
        let asked = server.asked();
        assert_eq!(fields(&asked[0].body)["subject_token"], "pod-token");
        assert_eq!(asked[1].line, "POST /sa:generateAccessToken");
        assert_eq!(asked[1].headers["authorization"], "Bearer federated");
        assert!(asked[1].body.contains(GOOGLE_SCOPE), "{}", asked[1].body);

        // The same token in a JSON file, laid out for people to read.
        let written = serde_json::json!({ "id_token": "json-token", "for": "dagpane" });
        std::fs::write(&token, serde_json::to_string_pretty(&written).unwrap()).unwrap();
        let mut config = config;
        config["credential_source"]["format"] =
            serde_json::json!({ "type": "json", "subject_token_field_name": "id_token" });
        std::fs::write(&file, config.to_string()).unwrap();
        let of = [("GOOGLE_APPLICATION_CREDENTIALS", file.to_str().unwrap())];
        let again = super::tests::tokens(Cloud::Google, &nobody(), &of);
        assert_eq!(again.token().unwrap(), "ya29.sa");
        assert_eq!(
            fields(&server.asked()[2].body)["subject_token"],
            "json-token"
        );
        // One that holds two lines is still not a token.
        std::fs::write(&token, r#"{"id_token": "a\nb"}"#).unwrap();
        let again = super::tests::tokens(Cloud::Google, &nobody(), &of);
        assert!(again.token().is_err());
        assert_eq!(server.asked().len(), 4, "and is sent to nobody");
    }

    #[test]
    fn a_laptop_uses_what_gcloud_left() {
        let server = Server::start(given("ya29.me"));
        let dir = tempfile::tempdir().unwrap();
        let config = serde_json::json!({
            "type": "authorized_user", "client_id": "c", "client_secret": "s",
            "refresh_token": "r", "token_uri": format!("{}/token", server.url),
        });
        std::fs::write(
            dir.path().join("application_default_credentials.json"),
            config.to_string(),
        )
        .unwrap();
        let tokens = tokens(
            Cloud::Google,
            &nobody(),
            &[("CLOUDSDK_CONFIG", dir.path().to_str().unwrap())],
        );
        assert_eq!(tokens.token().unwrap(), "ya29.me");
        assert_eq!(fields(&server.asked()[0].body)["refresh_token"], "r");
    }

    #[test]
    fn a_pod_on_aks_exchanges_its_token() {
        let server = Server::start(given("eyJ.aks"));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("token");
        std::fs::write(&file, "pod-token").unwrap();
        let tokens = tokens(
            Cloud::Azure,
            &nobody(),
            &[
                ("AZURE_FEDERATED_TOKEN_FILE", file.to_str().unwrap()),
                ("AZURE_TENANT_ID", "11-22"),
                ("AZURE_CLIENT_ID", "app"),
                ("AZURE_AUTHORITY_HOST", &format!("{}/", server.url)),
            ],
        );
        assert_eq!(tokens.token().unwrap(), "eyJ.aks");
        let asked = server.asked();
        assert_eq!(asked[0].line, "POST /11-22/oauth2/v2.0/token");
        let form = fields(&asked[0].body);
        assert_eq!(form["client_assertion"], "pod-token");
        assert_eq!(form["scope"], "https://storage.azure.com/.default");
        assert_eq!(form["client_id"], "app");
    }

    /// The metadata service writes its numbers as text, and the platform's endpoint says when and
    /// not how long.
    #[test]
    fn a_managed_identity_is_asked_for_where_the_platform_has_it() {
        let server = Server::start(|asked| {
            let body = match asked.line.contains("/metadata/") {
                true => r#"{"access_token":"vm","expires_in":"3599"}"#,
                false => r#"{"access_token":"app","expires_on":"4102444800"}"#,
            };
            (200, body.to_string())
        });
        let vm = tokens(Cloud::Azure, &server.url, &[("AZURE_CLIENT_ID", "mine")]);
        assert_eq!(vm.token().unwrap(), "vm");
        let app = tokens(
            Cloud::Azure,
            &nobody(),
            &[
                ("IDENTITY_ENDPOINT", &format!("{}/msi/token", server.url)),
                ("IDENTITY_HEADER", "h"),
            ],
        );
        assert_eq!(app.token().unwrap(), "app");
        let asked = server.asked();
        let (path, query) = asked[0].line.split_once('?').unwrap();
        assert_eq!(path, "GET /metadata/identity/oauth2/token");
        assert_eq!(asked[0].headers["metadata"], "true");
        let query = fields(query);
        assert_eq!(query["client_id"], "mine");
        assert_eq!(query["resource"], AZURE_RESOURCE);
        assert_eq!(asked[1].headers["x-identity-header"], "h");
    }

    #[test]
    fn a_refusal_names_where_and_why_and_no_secret() {
        let server = Server::start(|_| {
            (
                401,
                r#"{"error":"invalid_client","error_description":"no such secret"}"#.to_string(),
            )
        });
        let secret = |authority: &str| {
            tokens(
                Cloud::Azure,
                &nobody(),
                &[
                    ("AZURE_CLIENT_SECRET", "hunter2"),
                    ("AZURE_TENANT_ID", "t"),
                    ("AZURE_CLIENT_ID", "app"),
                    ("AZURE_AUTHORITY_HOST", authority),
                ],
            )
            .token()
            .unwrap_err()
        };
        let refused = secret(&server.url);
        assert_eq!(refused.kind, Kind::Refused);
        for says in [
            "workload identity: `AZURE_FEDERATED_TOKEN_FILE` is not set",
            "a client's secret: ",
            "HTTP 401, invalid_client: no such secret",
        ] {
            assert!(refused.why.contains(says), "{}", refused.why);
        }
        assert!(!refused.why.contains("hunter2"), "{}", refused.why);

        // In clear, to another machine: not sent at all.
        let clear = secret("http://login.example.com");
        assert_eq!(clear.kind, Kind::Misconfigured);
        assert!(clear.why.contains("only over https"), "{}", clear.why);

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key.json");
        for (holds, says) in [
            ("hunter2", "does not hold JSON"),
            (
                r#"{"type":"service_account","client_email":"e","private_key":"hunter2"}"#,
                "not an RSA key",
            ),
            (r#"{"type":"gdch_service_account"}"#, "is of the type"),
        ] {
            std::fs::write(&file, holds).unwrap();
            let why = tokens(
                Cloud::Google,
                &nobody(),
                &[("GOOGLE_APPLICATION_CREDENTIALS", file.to_str().unwrap())],
            )
            .token()
            .unwrap_err();
            assert_eq!(why.kind, Kind::Misconfigured);
            assert!(why.why.contains(says), "{}", why.why);
            assert!(!why.why.contains("hunter2"), "{}", why.why);
        }
    }
}
