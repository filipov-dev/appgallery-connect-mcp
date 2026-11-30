//! Сквозные тесты HTTP-режима: настоящий HTTP-сервер на loopback, AppGallery Connect API и
//! выпуск токенов подменены `wiremock`, запросы MCP отправляются вручную через `reqwest`.
//! Учётные данные API-клиента выдуманы в тесте и читаются из файла секрета с правами 0600,
//! как секрет Docker.

use std::path::Path;

use appgallery_connect_api::{MemoryStore, Region};
use mcp_kit::approval::testing::MemoryStore as Approvals;
use mcp_kit::settings::{Limits, ProfileConfig};
use mcp_kit::{AccessLevel as Level, ProfileAccess};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::profiles::ProfileSettings;
use crate::testing::{
    access_token as huawei_token, client_id, client_secret, credentials, sign_in, token_server,
};

const PROTOCOL_VERSION: &str = "2025-06-18";
const TAG: &str = "http";

/// Токены доступа клиентов: собираются из частей, длина — не меньше минимальной.
fn access_token(name: &str) -> String {
    format!("{name}-{}", "0123456789abcdef".repeat(3))
}

fn hash_hex(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Запись `[[tokens]]` с дополнительными полями `extra`.
fn token(name: &str, extra: &str) -> String {
    format!(
        "\n[[tokens]]\nname = \"{name}\"\nsha256 = \"{}\"\n{extra}\n",
        hash_hex(&access_token(name))
    )
}

/// Токены тестового сервера.
fn tokens() -> String {
    [
        token("reader", ""),
        token(
            "writer",
            "access = \"write\"\ntoolsets = [\"apps\", \"listing\"]",
        ),
    ]
    .concat()
}

fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Файл секрета (только секрет API-клиента, как секрет Docker) и поля с его путём,
/// идентификатором клиента и регионом.
fn secret_file(dir: &Path) -> String {
    let path = dir.join("agc-client-secret");
    std::fs::write(&path, format!("{}\n", client_secret(TAG))).unwrap();
    chmod(&path, 0o600);
    format!(
        "secret_file = {path:?}\nclient_id = \"{}\"\nregion = \"cn\"\n",
        client_id(TAG)
    )
}

fn parse(text: &str) -> HttpFile {
    HttpFile::parse(text, &HTTP_SPEC).unwrap()
}

/// Настройки без профилей и системного хранилища, как в контейнере.
fn load(text: &str) -> anyhow::Result<HttpSetup> {
    HttpSetup::load(parse(text), &MemoryStore::new(), None, None)
}

/// Текст ошибки запуска с такими настройками.
fn load_error(text: &str) -> String {
    format!("{:#}", load(text).err().unwrap())
}

struct TestServer {
    base: String,
    http: reqwest::Client,
    cancel: CancellationToken,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Сервер с доступом `write`, секретом из файла, токенами [`tokens`] и полями `extra`.
/// AppGallery Connect API и выпуск токенов — на `api`.
async fn start(api: &MockServer, extra: &str) -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let secret = secret_file(dir.path());
    let setup = load(&format!(
        "access = \"write\"\n{secret}{extra}\n{}",
        tokens()
    ))
    .unwrap();
    serve(api, setup).await
}

/// Запускает HTTP-сервер из готовых настроек; API — на `api`.
async fn serve(api: &MockServer, mut setup: HttpSetup) -> TestServer {
    setup.config.base_url = Some(api.uri());
    setup.config.retry.max_retries = 0;
    // Бинарника с `jq-worker` у модульного теста нет: фильтр — в потоке.
    setup.options.jq = appgallery_connect_mcp_core::JqRunner::in_process();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut options = setup.http.clone();
    options.allowed_hosts = allowed_hosts(addr, &[]);
    let clients = setup.clients().unwrap();
    let cancel = CancellationToken::new();
    let app = router(clients, &options, cancel.clone());
    let shutdown = cancel.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
            .await;
    });
    TestServer {
        base: format!("http://{addr}"),
        http: reqwest::Client::new(),
        cancel,
    }
}

impl TestServer {
    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}{MCP_PATH}", self.base))
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .header("mcp-protocol-version", PROTOCOL_VERSION)
            .body(body.to_string())
    }

    fn authed(&self, name: &str, body: &Value) -> reqwest::RequestBuilder {
        self.post(body)
            .header("authorization", format!("Bearer {}", access_token(name)))
    }

    async fn send(request: reqwest::RequestBuilder) -> (u16, String) {
        let response = request.send().await.unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    async fn rpc(&self, name: &str, body: &Value) -> Value {
        let (status, body) = Self::send(self.authed(name, body)).await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    async fn tools(&self, name: &str) -> Vec<Value> {
        let message = self.rpc(name, &list_tools()).await;
        message["result"]["tools"].as_array().unwrap().clone()
    }
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        }
    })
}

fn list_tools() -> Value {
    json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
}

fn call(name: &str, args: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {"name": name, "arguments": args}
    })
}

fn names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect()
}

fn assert_no_secrets(text: &str) {
    assert!(
        !text.contains(&client_secret(TAG)),
        "client secret in: {text}"
    );
    assert!(!text.contains(&client_id(TAG)), "client ID in: {text}");
    assert!(!text.contains(&huawei_token()), "Huawei token in: {text}");
    for name in ["reader", "writer"] {
        assert!(
            !text.contains(&access_token(name)),
            "access token in: {text}"
        );
    }
}

/// Выпуск токена для учётных данных из файла секрета и `get_app_info`.
async fn mount_api() -> MockServer {
    let api = token_server(&crate::testing::credentials(TAG)).await;
    Mock::given(method("GET"))
        .and(path("/api/publish/v2/app-info"))
        .and(query_param("appId", "100000001"))
        .and(header("client_id", client_id(TAG).as_str()))
        .and(header(
            "authorization",
            format!("Bearer {}", huawei_token()).as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": {"code": 0, "msg": "success"},
            "appInfo": {"defaultLang": "en-US", "releaseState": 0}
        })))
        .expect(1)
        .mount(&api)
        .await;
    api
}

#[tokio::test]
async fn health_needs_no_token() {
    let api = MockServer::start().await;
    let server = start(&api, "").await;
    let response = server
        .http
        .get(format!("{}{HEALTH_PATH}", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "appgallery-connect-mcp");
    assert_eq!(body["mcp_endpoint"], MCP_PATH);
}

#[tokio::test]
async fn missing_malformed_or_foreign_token_is_401() {
    let api = MockServer::start().await;
    let server = start(&api, "").await;

    let response = server.post(&initialize()).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 401);
    assert_eq!(
        response.headers()["www-authenticate"],
        "Bearer realm=\"appgallery-connect-mcp\""
    );
    let body = response.text().await.unwrap();
    assert!(
        body.contains("Authorization: Bearer <access token>"),
        "{body}"
    );

    let foreign = access_token("stranger");
    let short = "short-token";
    let cases = [
        (format!("Bearer {foreign}"), "invalid_token"),
        (format!("bearer {foreign}"), "invalid_token"),
        (format!("Bearer {short}"), "invalid_request"),
        (
            format!("Basic {}", access_token("reader")),
            "invalid_request",
        ),
        (access_token("reader"), "invalid_request"),
        ("Bearer".to_owned(), "invalid_request"),
        // Хеш из настроек вместо самого токена — тоже чужой токен.
        (
            format!("Bearer {}", hash_hex(&access_token("reader"))),
            "invalid_token",
        ),
    ];
    for (value, error) in cases {
        let response = server
            .post(&initialize())
            .header("authorization", value.as_str())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 401, "{value}");
        let challenge = response.headers()["www-authenticate"].to_str().unwrap();
        assert!(challenge.contains(&format!("error=\"{error}\"")), "{value}");
        let body = response.text().await.unwrap();
        assert!(!body.contains(&foreign) && !body.contains(short), "{body}");
        assert_no_secrets(&body);
    }

    // Два заголовка Authorization — неоднозначно, отклоняется.
    let response = server
        .post(&initialize())
        .header(
            "authorization",
            format!("Bearer {}", access_token("reader")),
        )
        .header(
            "authorization",
            format!("Bearer {}", access_token("writer")),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);

    // До AppGallery Connect API и выпуска токенов ничего не дошло.
    assert!(api.received_requests().await.unwrap_or_default().is_empty());
}

#[tokio::test]
async fn foreign_host_and_origin_are_403_even_without_token() {
    let api = MockServer::start().await;
    let server = start(&api, "allowed_origins = [\"http://localhost:6274\"]").await;
    let (status, body) =
        TestServer::send(server.post(&initialize()).header("host", "evil.example")).await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("`allowed_hosts`"), "{body}");
    let (status, body) = TestServer::send(
        server
            .authed("reader", &initialize())
            .header("origin", "http://evil.example"),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("`allowed_origins`"), "{body}");
    let (status, _) = TestServer::send(
        server
            .authed("reader", &initialize())
            .header("origin", "http://localhost:6274"),
    )
    .await;
    assert_eq!(status, 200);
    assert!(api.received_requests().await.unwrap_or_default().is_empty());
}

#[tokio::test]
async fn reader_calls_the_api_with_the_server_credentials() {
    let api = mount_api().await;
    let server = start(&api, "").await;

    let message = server.rpc("reader", &initialize()).await;
    let text = message.to_string();
    let instructions = message["result"]["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("runs remotely over HTTP"),
        "{instructions}"
    );
    assert!(instructions.contains("server operator"), "{instructions}");
    assert!(!instructions.contains("auth login"), "{instructions}");
    assert!(
        instructions.contains("has no file directory"),
        "{instructions}"
    );
    assert_no_secrets(&text);
    // Запуск и `initialize` обходятся без сети: токен ещё не запрошен.
    assert!(api.received_requests().await.unwrap_or_default().is_empty());

    let tools = server.tools("reader").await;
    let tool_names = names(&tools);
    assert!(
        tool_names.contains(&"get_app_info".to_owned()),
        "{tool_names:?}"
    );
    assert!(tool_names.contains(&"release_status".to_owned()));
    // Только чтение, без инструментов, которым нужен файл.
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == json!(true))
    );
    assert!(!tool_names.contains(&"update_app_info".to_owned()));
    assert!(!tool_names.contains(&"listing_export".to_owned()));
    // Динамических наборов в HTTP-режиме нет.
    assert!(!tool_names.contains(&"enable_toolset".to_owned()));

    let result = server
        .rpc(
            "reader",
            &call("get_app_info", json!({"appId": "100000001"})),
        )
        .await;
    let text = result.to_string();
    assert_eq!(result["result"]["isError"], json!(false), "{text}");
    assert!(text.contains("en-US"), "{text}");
    assert_no_secrets(&text);

    // Заголовок Authorization клиента к Huawei не уходит.
    for request in api.received_requests().await.unwrap() {
        let auth = request
            .headers
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        assert!(!auth.contains(&access_token("reader")), "{auth}");
    }
}

#[tokio::test]
async fn read_token_neither_sees_nor_calls_write_tools() {
    let api = MockServer::start().await;
    let server = start(&api, "").await;
    let reader = names(&server.tools("reader").await);
    let writer_tools = server.tools("writer").await;
    let writer = names(&writer_tools);
    assert!(
        writer_tools
            .iter()
            .any(|t| t["annotations"]["readOnlyHint"] == json!(false)),
        "{writer:?}"
    );
    // Наборы токена: apps и listing, без reviews и releases по умолчанию.
    assert!(writer.contains(&"update_app_info".to_owned()), "{writer:?}");
    assert!(reader.contains(&"list_reviews".to_owned()), "{reader:?}");
    assert!(!writer.contains(&"list_reviews".to_owned()), "{writer:?}");
    assert!(
        !reader.contains(&"update_app_info".to_owned()),
        "{reader:?}"
    );

    // Вызов инструмента записи токеном чтения — ошибка инструмента, запрос в API не уходит.
    let message = server
        .rpc(
            "reader",
            &call(
                "update_app_info",
                json!({"appId": "100000001", "body": {"defaultLang": "en-US"}}),
            ),
        )
        .await;
    assert_eq!(message["result"]["isError"], json!(true), "{message}");
    let text = message.to_string();
    assert!(text.contains("server operator"), "{text}");
    assert!(!text.contains("appgallery-connect-mcp ui"), "{text}");
    // `api_request` токена чтения тоже не пишет.
    let message = server
        .rpc(
            "reader",
            &call(
                "api_request",
                json!({"method": "PUT", "path": "/api/publish/v2/app-info", "body": {}}),
            ),
        )
        .await;
    assert_eq!(message["result"]["isError"], json!(true), "{message}");
    // Удаление и выпуск (destructive) недоступны никому: доступ сервера — `write`.
    let message = server
        .rpc("writer", &call("release_submit", json!({})))
        .await
        .to_string();
    assert!(message.contains("destructive"), "{message}");
    assert!(api.received_requests().await.unwrap_or_default().is_empty());
}

#[tokio::test]
async fn large_request_body_is_413() {
    let api = MockServer::start().await;
    let server = start(&api, "max_request_bytes = 1024").await;
    let big = call("get_app_info", json!({"jq": "x".repeat(4096)}));
    let (status, _) = TestServer::send(server.authed("reader", &big)).await;
    assert_eq!(status, 413);
    assert!(api.received_requests().await.unwrap_or_default().is_empty());
}

#[tokio::test]
async fn allowed_path_enables_file_tools_on_the_server() {
    let api = MockServer::start().await;
    let files = tempfile::tempdir().unwrap();
    let server = start(&api, &format!("allow_path = [{:?}]", files.path())).await;
    let tools = names(&server.tools("writer").await);
    assert!(tools.contains(&"listing_export".to_owned()), "{tools:?}");
    let message = server.rpc("writer", &initialize()).await;
    let instructions = message["result"]["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("paths on the server"),
        "{instructions}"
    );
    assert!(!instructions.contains("mcp ui"), "{instructions}");
}

#[test]
fn settings_and_files_are_checked_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let secret = secret_file(dir.path());
    let tokens = tokens();

    for (text, expected) in [
        ("access = \"write\"\n".to_owned(), "no access tokens"),
        // Токен с записью при сервере только на чтение — ошибка, а не понижение.
        (tokens.clone(), "token `writer` has access `write`"),
        (format!("profil = \"x\"\n{tokens}"), "unknown field"),
        // Наборов по запросу в HTTP нет: сервер не хранит сеансы.
        (
            format!("dynamic_toolsets = true\n{}", token("reader", "")),
            "unknown field `dynamic_toolsets`",
        ),
        // Токен открытым текстом вместо SHA-256.
        (
            format!(
                "[[tokens]]\nname = \"plain\"\nsha256 = \"{}\"\n",
                access_token("plain")
            ),
            "64 hex characters",
        ),
    ] {
        let err = HttpFile::parse(&text, &HTTP_SPEC).unwrap_err().to_string();
        assert!(err.contains(expected), "{text}: {err}");
        assert!(!err.contains(&access_token("plain")), "{err}");
    }

    let reader = token("reader", "");
    let path = dir.path().join("agc-client-secret");
    for (text, expected) in [
        // Профиль, а каталога профилей нет — подсказка про `secret_file`.
        (reader.clone(), "`secret_file`"),
        (format!("profile = \"a/b\"\n{secret}{reader}"), "a/b"),
        (
            format!("client_id = \"{}\"\n{reader}", client_id(TAG)),
            "`client_id` is used only with `secret_file`",
        ),
        // Секрет без идентификатора клиента.
        (
            format!("secret_file = {path:?}\nregion = \"cn\"\n{reader}"),
            "set `client_id`",
        ),
        (
            format!("region = \"mars\"\n{reader}"),
            "`region`: unknown region `mars`",
        ),
        (
            format!("{secret}toolsets = [\"nope\"]\n{reader}"),
            "unknown toolset `nope`",
        ),
        (
            format!("{secret}{}", token("reader", "toolsets = [\"nope\"]")),
            "token `reader`: unknown toolset `nope`",
        ),
        (
            format!("{secret}tools_file = [\"/no/tools.toml\"]\n{reader}"),
            "/no/tools.toml",
        ),
    ] {
        let err = load_error(&text);
        assert!(err.contains(expected), "{text}: {err}");
        assert!(!err.contains(&client_secret(TAG)), "{err}");
    }
    let missing = format!(
        "{secret}allow_path = [{:?}]\n{reader}",
        dir.path().join("missing")
    );
    let err = load(&missing).and_then(HttpSetup::clients).err().unwrap();
    assert!(format!("{err:#}").contains("missing"), "{err:#}");

    // Секрет, открытый другим пользователям, — ошибка запуска.
    chmod(&path, 0o644);
    let err = load_error(&format!("{secret}{reader}"));
    assert!(err.contains("accessible by other users"), "{err}");
    assert!(!err.contains(&client_secret(TAG)), "{err}");
    chmod(&path, 0o600);

    let setup = load(&format!(
        "access = \"write\"\ntoolsets = [\"apps\"]\n{secret}{tokens}"
    ))
    .unwrap();
    assert_eq!(setup.listen.to_string(), DEFAULT_LISTEN);
    assert_eq!(setup.http.max_request_bytes, DEFAULT_MAX_REQUEST_BYTES);
    assert_eq!(setup.options.max_access, AccessLevel::Write);
    assert_eq!(setup.options.toolsets, Some(vec!["apps".to_owned()]));
    assert!(setup.options.http);
    assert!(!setup.options.local_files());
    assert_eq!(setup.config.region, Region::Cn);
    assert_eq!(setup.config.credentials, Some(credentials(TAG)));
    assert_eq!(setup.config.timeout, Duration::from_secs(60));
    assert_eq!(setup.config.max_response_bytes, 262_144);
    // В логах запуска — только имена токенов, в настройках клиента — ни секрета, ни
    // идентификатора.
    let debug = format!("{:?} {:?}", setup.tokens, setup.config);
    assert!(debug.contains("reader") && !debug.contains(&hash_hex(&access_token("reader"))));
    assert!(!debug.contains(&client_secret(TAG)), "{debug}");
    assert!(!debug.contains(&client_id(TAG)), "{debug}");
    let clients = setup.clients().unwrap();
    let toolsets: Vec<_> = clients
        .servers
        .iter()
        .map(|server| server.options().toolsets.clone().unwrap().join(","))
        .collect();
    assert_eq!(toolsets, ["apps", "apps,listing"]);

    // Поля файла доходят до сервера.
    let setup = load(&format!(
        "listen = \"127.0.0.1:1234\"\nallowed_hosts = [\"mcp.example:443\"]\nprofile = \"team\"\n\
         timeout = 600\nmax_response_bytes = 1024\nmax_request_bytes = 2048\n{secret}{reader}"
    ))
    .unwrap();
    assert_eq!(setup.listen.to_string(), "127.0.0.1:1234");
    assert!(
        setup
            .http
            .allowed_hosts
            .contains(&"mcp.example:443".to_owned())
    );
    assert_eq!(setup.http.max_request_bytes, 2048);
    assert_eq!(setup.options.profile.as_deref(), Some("team"));
    assert_eq!(setup.config.timeout, Duration::from_secs(600));
    assert_eq!(setup.config.max_response_bytes, 1024);
}

/// Профили обоих типов с правами записи в каталоге `files`, их учётные данные, API-клиент
/// проекта и секрет приложения.
fn profiles(dir: &Path) -> (ProfileRepo, MemoryStore, ProfileAccess) {
    let files = dir.join("files");
    std::fs::create_dir(&files).unwrap();
    let access = ProfileAccess::new(Level::Write, vec![files])
        .canonicalized()
        .unwrap();
    let repo = ProfileRepo::in_dir(dir.join("config"));
    let store = MemoryStore::new();
    for name in ["client", "user"] {
        let mut settings = ProfileSettings {
            region: Region::Ru,
            apps: vec!["100000001".into()],
            packages: vec!["com.example.app".into()],
            ..ProfileSettings::default()
        };
        if name == "user" {
            settings.kind = ProfileKind::Oauth;
            settings.team_id = Some("5100".into());
            store.set_oauth(name, &sign_in(TAG)).unwrap();
        } else {
            settings.projects = vec!["100".into()];
            store.set(name, &credentials(TAG)).unwrap();
            store
                .set_project(name, "100", &credentials("project"))
                .unwrap();
        }
        // Настройки stdio в HTTP-режиме не действуют.
        settings.set_config(&ProfileConfig {
            access: access.clone(),
            toolsets: vec!["iap".into()],
            dynamic_toolsets: true,
            tools_file: vec![dir.join("missing.toml")],
            limits: Limits {
                timeout: Some(7),
                max_response_bytes: Some(7),
                log_level: Some("trace".into()),
            },
        });
        repo.upsert(name, settings).unwrap();
    }
    (repo, store, access)
}

#[test]
fn access_is_limited_by_the_profile_of_the_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, store, access) = profiles(dir.path());
    let levels = |setup: &HttpSetup| -> Vec<AccessLevel> {
        setup
            .variants
            .iter()
            .map(|variant| variant.access)
            .collect()
    };
    for profile in ["client", "user"] {
        let text = |level: &str| {
            format!(
                "access = \"{level}\"\nprofile = \"{profile}\"\nallow_path = [{:?}]\n{}",
                access.allow_path[0],
                tokens(),
            )
        };
        let load = |text: &str, approvals: &Approvals| {
            HttpSetup::load(parse(text), &store, Some(&repo), Some(approvals))
        };

        // Не одобрено: только чтение, без каталогов и с пониженными токенами. API-клиенты
        // проектов работают с теми же правами.
        let approvals = Approvals::default();
        let setup = load(&text("write"), &approvals).unwrap();
        let warning = setup.warning.as_deref().unwrap();
        assert!(
            warning.contains(&format!("profile `{profile}`")),
            "{warning}"
        );
        assert!(warning.contains("appgallery-connect-mcp ui"), "{warning}");
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert!(!setup.options.local_files());
        assert_eq!(levels(&setup), [AccessLevel::Read; 2]);
        assert_eq!(
            setup.config.projects.len(),
            usize::from(profile == "client")
        );
        for server in setup.clients().unwrap().servers {
            assert_eq!(server.options().max_access, AccessLevel::Read);
            assert!(server.files().is_disabled());
        }

        // Одобрено другому профилю — то же самое.
        approvals.save("other", &access).unwrap();
        let setup = load(&text("write"), &approvals).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);

        // Одобрено: права файла действуют, остальные настройки stdio — нет.
        approvals.save(profile, &access).unwrap();
        let setup = load(&text("write"), &approvals).unwrap();
        assert_eq!(setup.warning, None);
        assert_eq!(setup.options.max_access, AccessLevel::Write);
        assert_eq!(setup.options.allowed_paths, access.allow_path);
        assert_eq!(levels(&setup), [AccessLevel::Read, AccessLevel::Write]);
        assert_eq!(setup.options.toolsets, None);
        assert!(!setup.options.dynamic_toolsets);
        assert!(setup.options.custom_tools.is_empty());
        assert_eq!(setup.config.timeout, Duration::from_secs(60));
        assert_eq!(setup.config.max_response_bytes, 262_144);
        // Учётная запись — из профиля.
        assert_eq!(setup.config.region, Region::Ru);
        assert_eq!(setup.options.apps, ["100000001"]);
        assert_eq!(setup.options.packages, ["com.example.app"]);

        // Прав профиля без `access` в файле мало: сервер только читает.
        let setup = load(
            &format!("profile = \"{profile}\"\n{}", token("reader", "")),
            &approvals,
        )
        .unwrap();
        assert_eq!(setup.warning, None);
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert!(!setup.options.local_files());

        // Больше, чем в профиле, — ошибка, даже если одобрено больше.
        let more = ProfileAccess::new(Level::Destructive, access.allow_path.clone());
        approvals.save(profile, &more).unwrap();
        let err = load(&text("destructive"), &approvals).err().unwrap();
        let err = format!("{err:#}");
        assert!(err.contains("asks for more than profile"), "{err}");
        let outside = format!(
            "access = \"write\"\nprofile = \"{profile}\"\nallow_path = [{:?}]\n{}",
            dir.path(),
            tokens(),
        );
        let err = load(&outside, &approvals).err().unwrap().to_string();
        assert!(err.contains("asks for more than profile"), "{err}");

        // Хранилище недоступно — только чтение.
        let broken = Approvals {
            broken: true,
            ..Approvals::default()
        };
        let setup = load(&text("write"), &broken).unwrap();
        assert!(setup.warning.is_some());
        assert_eq!(setup.options.max_access, AccessLevel::Read);
    }
}

#[test]
fn access_is_checked_before_the_credentials_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, _, _) = profiles(dir.path());
    // В хранилище пусто: первой всё равно приходит ошибка о правах.
    let load = |text: &str| {
        let approvals = Approvals::default();
        let store = MemoryStore::new();
        let setup = HttpSetup::load(parse(text), &store, Some(&repo), Some(&approvals));
        format!("{:#}", setup.err().unwrap())
    };
    let reader = token("reader", "");
    for profile in ["client", "user"] {
        let err = load(&format!(
            "access = \"destructive\"\nprofile = \"{profile}\"\n{reader}"
        ));
        assert!(err.contains("asks for more than profile"), "{err}");
    }
    // Нет учётных данных — подсказка про вход.
    let err = load(&format!("profile = \"client\"\n{reader}"));
    assert!(err.contains("auth login --profile client"), "{err}");
    // Профиль без настроек (и профиль по умолчанию) — только чтение.
    let err = load(&format!("access = \"write\"\n{reader}"));
    assert!(err.contains("profile `default`"), "{err}");
    assert!(err.contains("asks for more than profile"), "{err}");
    let err = load(&reader);
    assert!(err.contains("cannot load profile `default`"), "{err}");
}

/// Учётные данные не из профиля: ни его прав, ни одобрения файлу не нужно, а записи
/// хранилища (в том числе API-клиенты проектов) не читаются.
#[test]
fn access_of_the_file_is_enough_with_a_secret_file() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, store, _) = profiles(dir.path());
    let secret = secret_file(dir.path());
    for profile in ["client", "user", "missing"] {
        let text = format!(
            "access = \"destructive\"\nprofile = \"{profile}\"\nallow_path = [{:?}]\n{secret}{}",
            dir.path(),
            tokens()
        );
        let approvals = Approvals {
            broken: true,
            ..Approvals::default()
        };
        let setup = HttpSetup::load(parse(&text), &store, Some(&repo), Some(&approvals)).unwrap();
        assert_eq!(setup.warning, None);
        assert_eq!(setup.options.max_access, AccessLevel::Destructive);
        assert!(setup.options.local_files());
        assert_eq!(setup.variants[1].access, AccessLevel::Write);
        assert_eq!(setup.config.credentials, Some(credentials(TAG)));
        assert!(setup.config.oauth.is_none());
        assert!(setup.config.projects.is_empty() && setup.config.apps.is_empty());
        // `region` файла важнее региона профиля.
        assert_eq!(setup.config.region, Region::Cn);
    }
}

#[test]
fn region_comes_from_the_file_or_the_profile() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, store, _) = profiles(dir.path());
    let reader = token("reader", "");
    let json = dir.path().join("credentials.json");
    std::fs::write(&json, credentials("json").to_stored_json()).unwrap();
    chmod(&json, 0o400);
    let secret = format!("secret_file = {json:?}\n");

    let region = |text: &str| {
        HttpSetup::load(parse(text), &store, Some(&repo), None)
            .unwrap()
            .config
            .region
    };
    let client = format!("profile = \"client\"\n{reader}");
    assert_eq!(region(&client), Region::Ru);
    assert_eq!(region(&format!("region = \"de\"\n{client}")), Region::De);
    // Файл секрета (JSON несёт и идентификатор клиента): регион сохранённого профиля.
    let setup = HttpSetup::load(
        parse(&format!("{secret}{client}")),
        &store,
        Some(&repo),
        None,
    )
    .unwrap();
    assert_eq!(setup.config.region, Region::Ru);
    assert_eq!(setup.config.credentials, Some(credentials("json")));
    assert_eq!(setup.options.apps, ["100000001"]);
    assert_eq!(
        region(&format!("region = \"de\"\n{secret}{client}")),
        Region::De
    );

    // Ни каталога профилей (контейнер), ни профиля в нём: регион не подставляется молча.
    let empty = ProfileRepo::in_dir(dir.path().join("empty"));
    let text = format!("{secret}{reader}");
    for repo in [None, Some(&empty)] {
        let err = HttpSetup::load(parse(&text), &store, repo, None)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("needs `region` (cn, de, sg or ru)"), "{err}");
        assert!(err.contains("profile `default`"), "{err}");
    }
    let setup = load(&format!("region = \"sg\"\n{text}")).unwrap();
    assert_eq!(setup.config.region, Region::Sg);
}

#[test]
fn custom_tools_come_only_from_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let secret = secret_file(dir.path());
    let repo = ProfileRepo::in_dir(dir.path());
    // `tools.toml` пользователя не читается, даже сломанный.
    std::fs::write(dir.path().join("tools.toml"), "broken").unwrap();
    let mine = dir.path().join("my.toml");
    std::fs::write(&mine, crate::cli::tools::tests::SAMPLE).unwrap();
    let load =
        |text: &str| HttpSetup::load(parse(text), &MemoryStore::new(), Some(&repo), None).unwrap();
    let reader = token("reader", "");
    let setup = load(&format!("{secret}{reader}"));
    assert!(setup.options.custom_tools.is_empty());
    let setup = load(&format!("{secret}tools_file = [{mine:?}]\n{reader}"));
    assert!(!setup.options.custom_tools.is_empty());
    setup.clients().unwrap();
}

#[test]
fn equal_tokens_share_settings() {
    let dir = tempfile::tempdir().unwrap();
    let text = [
        secret_file(dir.path()),
        token("a", "toolsets = [\"apps\"]"),
        token("b", "toolsets = [\" apps \"]"),
        token("c", ""),
    ]
    .concat();
    let setup = load(&text).unwrap();
    assert_eq!(setup.variants[0], setup.variants[1]);
    assert_ne!(setup.variants[0], setup.variants[2]);
    assert_eq!(setup.clients().unwrap().servers.len(), 3);
}

#[test]
fn example_config_is_valid() {
    let file = parse(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../http.example.toml"
    )));
    assert_eq!(file.config.access, ProfileAccess::read_only());
    assert_eq!(file.allowed_hosts, ["appgallery-connect-mcp"]);
    assert_eq!(
        file.service.secret_file.as_deref(),
        Some(Path::new("/run/secrets/agc-client-secret"))
    );
    parse_region(file.service.region.as_deref().unwrap()).unwrap();
    assert!(file.service.client_id.is_some());
    assert_eq!(file.tokens.clients().count(), 1);
}

/// Профиль со входом пользователя на хосте сервера: запросы идут от имени пользователя в
/// команде профиля, инструкции говорят об операторе, `region` не может увести с сайта
/// команды.
#[tokio::test]
async fn user_sign_in_profile_serves_over_http() {
    use crate::testing::{mount_user_sign_in, refresh_token, user_access_token};
    use appgallery_connect_api::OAuthEndpoints;

    let dir = tempfile::tempdir().unwrap();
    let (repo, store, _) = profiles(dir.path());
    let load = |region: &str, store: &MemoryStore| {
        let text = format!(
            "access = \"write\"\nprofile = \"user\"\n{region}{}",
            tokens()
        );
        HttpSetup::load(parse(&text), store, Some(&repo), None)
    };
    let err = format!("{:#}", load("region = \"cn\"\n", &store).err().unwrap());
    assert!(err.contains("site ru"), "{err}");
    assert!(err.contains("`region = \"cn\"`"), "{err}");
    // Нет входа в хранилище хоста — подсказка оператору про `auth login --oauth`.
    let err = format!("{:#}", load("", &MemoryStore::new()).err().unwrap());
    assert!(err.contains("auth login --oauth --profile user"), "{err}");

    let mut setup = load("region = \"ru\"\n", &store).unwrap();
    assert!(setup.config.credentials.is_none());
    let api = MockServer::start().await;
    mount_user_sign_in(&api, TAG, json!([])).await;
    Mock::given(method("GET"))
        .and(path("/api/publish/v2/app-info"))
        .and(header("oauth2Token", user_access_token().as_str()))
        .and(header("teamId", "5100"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": {"code": 0, "msg": "success"},
            "appInfo": {"defaultLang": "en-US"}
        })))
        .expect(1)
        .mount(&api)
        .await;
    let session = setup.config.oauth.as_mut().unwrap();
    assert_eq!(session.team_id.as_deref(), Some("5100"));
    session.endpoints = OAuthEndpoints::huawei()
        .with_token_url(&format!("{}/oauth2/v3/token", api.uri()))
        .unwrap();
    let server = serve(&api, setup).await;

    let message = server.rpc("reader", &initialize()).await;
    let instructions = message["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("team `5100`"), "{instructions}");
    assert!(instructions.contains("server operator"), "{instructions}");
    assert!(!instructions.contains("auth login"), "{instructions}");

    let result = server
        .rpc(
            "reader",
            &call("get_app_info", json!({"appId": "100000001"})),
        )
        .await;
    let text = result.to_string();
    assert_eq!(result["result"]["isError"], json!(false), "{text}");
    assert!(text.contains("en-US"), "{text}");
    assert!(!text.contains(&user_access_token()), "{text}");
    assert!(!text.contains(&refresh_token(TAG)), "{text}");
    // Comments API от имени пользователя не вызывается; подсказка — про оператора.
    let result = server
        .rpc(
            "reader",
            &call(
                "list_reviews",
                json!({
                    "appId": "100000001",
                    "countries": "RU",
                    "beginTime": 1_700_000_000_000_i64,
                    "endTime": 1_700_100_000_000_i64
                }),
            ),
        )
        .await;
    let text = result.to_string();
    assert_eq!(result["result"]["isError"], json!(true), "{text}");
    assert!(text.contains("server operator"), "{text}");
}
