//! `serve --http-config`: MCP-сервер через Streamable HTTP (`POST /mcp`) с учётными данными
//! на стороне сервера.
//!
//! Все настройки — в одном файле TOML: общие поля разбирает [`HttpConfig`], остальные —
//! [`HttpService`]. Настройки stdio из профиля (права, наборы, пределы, файлы инструментов,
//! логи) и `tools.toml` пользователя в HTTP-режиме не действуют.
//!
//! Сервер работает не на машине агента и обслуживает нескольких клиентов. Учётные данные
//! API-клиента AppGallery Connect остаются на сервере (системное хранилище по профилю или
//! файл секрета `secret_file`, [`super::secret_file`]) и по сети не ходят: клиенты присылают
//! только свой токен доступа к MCP в `Authorization: Bearer <токен>` ([`AccessTokens`]).
//! Своих учётных данных Huawei клиент не присылает. У каждого токена свой уровень доступа и
//! наборы инструментов: для каждого сочетания при запуске собирается свой
//! [`AppGalleryServer`], общий у них клиент API (и его access token Huawei).
//!
//! Файл настроек может изменить и агент. Поэтому с учётными данными профиля любого типа
//! права из файла ограничены правами профиля, на macOS — одобренными
//! ([`HttpConfig::limit_to_profile`]): это первый шаг, до чтения учётных данных (и
//! API-клиентов проектов, и секретов приложений профиля) и до построения чего-либо по
//! файлу. С `secret_file` (контейнер, профиля может не быть) права задаёт только файл:
//! секрет у оператора и так есть. Записи проектов и приложений из хранилища тогда не
//! читаются.
//!
//! Обработчик `/mcp` проверяет запрос до MCP в таком порядке: `Host` и `Origin` (403, защита
//! от DNS rebinding), токен доступа (401 с `WWW-Authenticate`). Затем убирает
//! `Authorization` из запроса, чтобы его значение не попало ни в какой отладочный вывод
//! частей запроса, и передаёт запрос `rmcp`. В логи пишется только имя токена из файла.
//!
//! Сервер без состояния (stateless Streamable HTTP, ответы `application/json`): сессий нет,
//! каждый POST обрабатывается независимо, поэтому динамических наборов здесь нет (включённые
//! наборы негде хранить между запросами). `rmcp` повторно проверяет `Host` и `Origin` с
//! теми же списками и ограничивает размер тела (413). Обработчик сервера — тот же
//! `ServerHandler`, что у stdio: инструменты, инструкции и всё, что ядро добавит, HTTP-режим
//! обслуживает без изменений.
//!
//! Профиль со входом пользователя (`auth login --oauth` на хосте сервера) работает и здесь:
//! refresh token берётся из хранилища хоста, новый refresh token туда же и сохраняется,
//! запросы идут от имени пользователя в команде профиля. `secret_file` всегда задаёт
//! API-клиент.
//!
//! Локальных файлов клиента у HTTP-сервера нет: файловые аргументы — только каталоги
//! сервера из `allow_path` (`ServerOptions::http`), без них инструменты, которым файл
//! обязателен, не регистрируются.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use appgallery_connect_api::{AccessLevel, ApiClient, ClientConfig, CredentialStore, KeyringStore};
use appgallery_connect_mcp_core::{AppGalleryServer, ServerOptions, Services, access_name};
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use mcp_kit::approval::{self, ApprovalStore};
use mcp_kit::http::{AccessTokens, HttpClient, HttpConfig, HttpSpec, MAX_TOKEN_LEN, MIN_TOKEN_LEN};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::{api_level, init_logging, secret_file, server_options, toolsets};
use crate::clients::EXE_STEM;
use crate::profiles::{
    DEFAULT_PROFILE, ProfileKind, ProfileRepo, load_profile_with, parse_region,
    save_rotated_sign_in, validate_profile_name,
};

/// Адрес по умолчанию: только локальные подключения. Порт отличается от соседних
/// MCP-серверов (8765-8768), чтобы их HTTP-режимы работали на одной машине.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8769";
/// Путь MCP-эндпоинта.
pub const MCP_PATH: &str = "/mcp";
/// Путь проверки готовности (без токена).
pub const HEALTH_PATH: &str = "/health";
/// Имена хостов, разрешённые в `Host` всегда (с любым портом).
pub const LOOPBACK_HOSTS: &[&str] = &["localhost", "127.0.0.1", "::1"];
/// Лимит тела запроса MCP по умолчанию: 1 MiB. Аргументы инструментов — JSON без файлов.
pub const DEFAULT_MAX_REQUEST_BYTES: usize = 1024 * 1024;
const CHALLENGE: &str = "Bearer realm=\"appgallery-connect-mcp\"";

/// Что есть в HTTP-режиме этого сервера.
const HTTP_SPEC: HttpSpec = HttpSpec {
    tokens: true,
    token_options: &[],
    files: true,
};

/// Поля файла настроек, кроме общих: откуда сервер берёт учётные данные.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpService {
    /// Профиль (по умолчанию `default`). Вместе с `secret_file` — только его регион,
    /// приложения и пакеты, если он есть.
    profile: Option<String>,
    /// Секрет API-клиента из файла вместо учётных данных профиля.
    secret_file: Option<PathBuf>,
    /// Идентификатор клиента, если в `secret_file` только секрет.
    client_id: Option<String>,
    /// Сайт AppGallery Connect (`cn`, `de`, `sg`, `ru`); по умолчанию — регион профиля.
    region: Option<String>,
}

/// Файл настроек HTTP-режима.
pub type HttpFile = HttpConfig<HttpService>;

/// Настройки HTTP-транспорта.
#[derive(Debug, Clone)]
pub struct HttpOptions {
    /// Допустимые значения `Host` (имя — с любым портом, или `имя:порт`).
    pub allowed_hosts: Vec<String>,
    /// Допустимые `Origin` браузерных клиентов; пусто — любой присланный `Origin` отклоняется.
    pub allowed_origins: Vec<String>,
    /// Лимит тела запроса MCP, байт.
    pub max_request_bytes: usize,
}

/// Всё, что нужно HTTP-режиму: адрес, транспорт, токены доступа и шаблон сервера.
pub struct HttpSetup {
    pub listen: SocketAddr,
    pub http: HttpOptions,
    pub tokens: AccessTokens,
    /// Настройки серверов токенов, в порядке токенов.
    variants: Vec<Variant>,
    /// Шаблон серверов токенов: уровень доступа сервера, наборы по умолчанию, файлы.
    pub options: ServerOptions,
    /// Клиент API с учётными данными сервера; токен выпускается при первом запросе.
    pub config: ClientConfig,
    /// Предупреждение для stderr: права файла урезаны до одобренных прав профиля.
    pub warning: Option<String>,
}

impl HttpSetup {
    /// Собирает настройки из файла. `repo` — каталог профилей; с `secret_file` его может не
    /// быть (контейнер). `approvals` — одобренные права (`None` на платформах без
    /// одобрения).
    pub fn load(
        mut file: HttpFile,
        store: &dyn CredentialStore,
        repo: Option<&ProfileRepo>,
        approvals: Option<&dyn ApprovalStore>,
    ) -> anyhow::Result<Self> {
        let HttpService {
            profile,
            secret_file,
            client_id,
            region,
        } = std::mem::take(&mut file.service);
        let profile = profile.unwrap_or_else(|| DEFAULT_PROFILE.to_owned());
        validate_profile_name(&profile)?;
        if client_id.is_some() && secret_file.is_none() {
            bail!(
                "`client_id` is used only with `secret_file`: without it the API client comes \
                 from profile `{profile}`"
            );
        }
        let region = region
            .as_deref()
            .map(parse_region)
            .transpose()
            .map_err(|err| anyhow!("`region`: {err}"))?;
        let found = match repo {
            Some(repo) => repo.get(&profile)?,
            None => None,
        };
        let saved_region = found.as_ref().map(|settings| settings.region);
        let settings = found.unwrap_or_default();
        let (apps, packages) = (settings.apps.clone(), settings.packages.clone());

        let mut warning = None;
        // Учётные данные сервера: файл секрета или профиль из хранилища хоста.
        let mut config = match secret_file {
            Some(path) => {
                let credentials = secret_file::load(&path, client_id.as_deref())?;
                // Без профиля регион молча не подставляется: кабинет на другом сайте сервер
                // не видит, и ошибка проявилась бы только на первом вызове API.
                let region = region.or(saved_region).ok_or_else(|| {
                    anyhow!(
                        "`secret_file` without a saved profile needs `region` (cn, de, sg or \
                         ru): the AppGallery Connect site of the API client (profile \
                         `{profile}` is not in the profiles file)"
                    )
                })?;
                if settings.kind == ProfileKind::Oauth {
                    tracing::warn!(
                        profile,
                        "secret_file задаёт API-клиент: вход пользователя профиля не используется"
                    );
                }
                ClientConfig::new(region, Some(credentials))
            }
            None => {
                if repo.is_none() {
                    bail!(
                        "cannot read the profiles: set `secret_file` in the file to the API \
                         client secret"
                    );
                }
                // Учётные данные профиля — только с его правами. Ниже этого места права и
                // токены файла уже ограничены, до него по ним ничего не строится.
                warning = file.limit_to_profile(
                    approvals,
                    EXE_STEM,
                    &profile,
                    &settings.config().access,
                )?;
                let saved_region = settings.region;
                let mut config = load_profile_with(settings, store, &profile)
                    .with_context(|| format!("cannot load profile `{profile}`"))?
                    .client_config();
                let region = region.unwrap_or(saved_region);
                // Регион входа пользователя — сайт его команды: другой хост команду не найдёт.
                if config.oauth.is_some() && region != saved_region {
                    bail!(
                        "profile `{profile}` signs in as a HUAWEI ID user in a team on the site \
                         {}; `region = \"{}\"` does not match it. Remove `region`, or sign in \
                         again with `appgallery-connect-mcp auth login --oauth --profile \
                         {profile}` to choose another team",
                        saved_region.slug(),
                        region.slug()
                    );
                }
                config.region = region;
                config
            }
        };
        config.timeout = Duration::from_secs(file.config.limits.timeout_secs());
        config.max_response_bytes = file.config.limits.response_bytes();

        let options = ServerOptions {
            profile: Some(profile),
            apps,
            packages,
            http: true,
            // Каталог конфигурации пользователя к HTTP-серверу не относится: только файлы
            // инструментов из `tools_file`.
            ..server_options(&file.config, None)?
        };
        let variants = file
            .tokens
            .clients()
            .map(|client| Variant::new(client, &options))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let listen = match file.listen {
            Some(listen) => listen,
            None => DEFAULT_LISTEN
                .parse()
                .context("invalid default listen address")?,
        };
        Ok(Self {
            listen,
            http: HttpOptions {
                allowed_hosts: allowed_hosts(listen, &file.allowed_hosts),
                allowed_origins: file.allowed_origins,
                max_request_bytes: file.max_request_bytes.unwrap_or(DEFAULT_MAX_REQUEST_BYTES),
            },
            tokens: file.tokens,
            variants,
            options,
            config,
            warning,
        })
    }

    /// Серверы токенов: по одному на сочетание уровня доступа и наборов, с общим клиентом
    /// API. Ошибка — например, недоступный каталог из `allow_path`.
    pub fn clients(self) -> anyhow::Result<Clients> {
        let api = ApiClient::new(self.config)
            .map_err(|err| anyhow!("cannot create the AppGallery Connect API client: {err}"))?;
        let mut built: Vec<(&Variant, AppGalleryServer)> = Vec::new();
        let mut servers = Vec::new();
        for (client, variant) in self.tokens.clients().zip(&self.variants) {
            if let Some((_, server)) = built.iter().find(|(known, _)| *known == variant) {
                servers.push(server.clone());
                continue;
            }
            let mut options = self.options.clone();
            options.max_access = variant.access;
            options.toolsets = variant.toolsets.clone();
            // Клон клиента делит с остальными HTTP-клиент и источник токенов: access token
            // Huawei один на сервер. Хранилища секретов в HTTP-режиме нет (`NoVault`):
            // системного хранилища в контейнере нет, а писать секреты в файлы нельзя.
            let server = AppGalleryServer::new(Services::new(api.clone()), options)
                .map_err(|err| anyhow!(err))
                .with_context(|| format!("access token `{}`", client.name))?;
            servers.push(server.clone());
            built.push((variant, server));
        }
        Ok(Clients {
            tokens: self.tokens,
            servers,
        })
    }
}

/// Сочетание настроек, для которого собирается отдельный сервер.
#[derive(Debug, PartialEq, Eq)]
struct Variant {
    access: AccessLevel,
    toolsets: Option<Vec<String>>,
}

impl Variant {
    /// Настройки токена; без своих наборов — наборы сервера. Неизвестный набор — ошибка.
    fn new(client: &HttpClient, base: &ServerOptions) -> anyhow::Result<Self> {
        let toolsets = match &client.toolsets {
            None => base.toolsets.clone(),
            Some(names) => Some(
                toolsets(names)
                    .and_then(|names| names.ok_or_else(|| anyhow!("`toolsets` has no names")))
                    .with_context(|| format!("token `{}`", client.name))?,
            ),
        };
        Ok(Self {
            access: api_level(client.access),
            toolsets,
        })
    }
}

/// Токены доступа и серверы клиентов (индекс сервера — номер токена).
pub struct Clients {
    tokens: AccessTokens,
    servers: Vec<AppGalleryServer>,
}

/// Разрешённые `Host`: loopback-имена, конкретный адрес из `listen` и `allowed_hosts` файла.
pub fn allowed_hosts(listen: SocketAddr, extra: &[String]) -> Vec<String> {
    let mut hosts: Vec<String> = LOOPBACK_HOSTS.iter().map(|h| (*h).to_owned()).collect();
    let ip = listen.ip();
    if !ip.is_unspecified() && !ip.is_loopback() {
        hosts.push(ip.to_string());
    }
    for host in extra {
        let host = host.trim().to_owned();
        if !host.is_empty() && !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

/// Состояние обработчика `/mcp`.
struct App {
    clients: Clients,
    config: StreamableHttpServerConfig,
    sessions: Arc<LocalSessionManager>,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
}

/// Маршруты сервера: `/mcp` (с токеном доступа) и `/health` (без токена).
pub fn router(clients: Clients, options: &HttpOptions, cancel: CancellationToken) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(options.allowed_hosts.clone())
        .with_allowed_origins(options.allowed_origins.clone())
        // Пустой список `Origin` — отклонять любой присланный `Origin`, а не пропускать все.
        .enforce_origin_validation()
        // Без сессий: каждый запрос самостоятельный, сервер ничего не хранит между запросами.
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(options.max_request_bytes)
        .with_cancellation_token(cancel);
    let app = Arc::new(App {
        clients,
        config,
        sessions: Arc::new(LocalSessionManager::default()),
        allowed_hosts: options.allowed_hosts.clone(),
        allowed_origins: options.allowed_origins.clone(),
    });
    Router::new()
        .route(HEALTH_PATH, get(health))
        .route(MCP_PATH, any(mcp).with_state(app))
}

/// Запуск из `serve --http-config`: настройки, серверы токенов, ожидание SIGINT/SIGTERM.
pub async fn run_from_file(path: &Path) -> anyhow::Result<()> {
    let file = HttpFile::load(path, &HTTP_SPEC)?;
    let start = || format!("cannot start with the HTTP config {}", path.display());
    init_logging(file.config.limits.log_level.as_deref()).with_context(start)?;
    // Каталог профилей нужен для учётных данных профиля; в контейнере его может не быть.
    let repo = ProfileRepo::open_default()
        .inspect_err(|err| tracing::debug!(error = %err, "каталог профилей недоступен"))
        .ok();
    let approvals = approval::platform_store(EXE_STEM);
    let mut setup = HttpSetup::load(file, &KeyringStore, repo.as_ref(), approvals.as_deref())
        .with_context(start)?;
    if let Some(warning) = &setup.warning {
        eprintln!("appgallery-connect-mcp: {warning}");
    }
    // Вход пользователя: новый refresh token — в хранилище хоста сервера (оператора).
    if let Some(profile) = &setup.options.profile {
        save_rotated_sign_in(&mut setup.config, profile);
    }
    tracing::info!(
        tokens = ?setup.tokens,
        access = access_name(setup.options.max_access),
        region = setup.config.region.slug(),
        local_files = setup.options.local_files(),
        "настройки MCP-сервера AppGallery Connect (HTTP)"
    );
    let listen = setup.listen;
    let http = setup.http.clone();
    let clients = setup.clients().with_context(start)?;
    run(clients, listen, http).await
}

/// Запускает сервер и ждёт SIGINT/SIGTERM.
pub async fn run(clients: Clients, listen: SocketAddr, options: HttpOptions) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    let addr = listener
        .local_addr()
        .context("cannot read the listen address")?;
    if !addr.ip().is_loopback() {
        // Предупреждение для человека, поэтому в stderr напрямую, независимо от уровня логов:
        // токены доступа идут открытым текстом, снаружи сервер должен быть доступен только
        // через TLS.
        eprintln!(
            "warning: listening on {addr}, not only on loopback. Access tokens travel in plain \
             HTTP: expose the server only through a TLS reverse proxy or a private network."
        );
    }
    tracing::info!(
        %addr,
        allowed_hosts = ?options.allowed_hosts,
        allowed_origins = ?options.allowed_origins,
        max_request_bytes = options.max_request_bytes,
        "запуск MCP-сервера AppGallery Connect по HTTP"
    );
    eprintln!("appgallery-connect-mcp: MCP endpoint http://{addr}{MCP_PATH}");

    let cancel = CancellationToken::new();
    let app = router(clients, &options, cancel.clone());
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            tracing::info!("получен сигнал завершения, останавливаю сервер");
            cancel.cancel();
        })
        .await
        .context("HTTP server failed")?;
    Ok(())
}

/// Ждёт SIGINT (Ctrl+C) или SIGTERM (`docker stop`, systemd).
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!(%err, "не удалось подписаться на SIGINT");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::warn!(%err, "не удалось подписаться на SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

async fn health() -> Response {
    json_response(
        StatusCode::OK,
        serde_json::json!({
            "status": "ok",
            "service": "appgallery-connect-mcp",
            "version": env!("CARGO_PKG_VERSION"),
            "mcp_endpoint": MCP_PATH,
        }),
    )
}

/// `/mcp`: проверки до MCP, затем запрос уходит серверу токена.
async fn mcp(State(app): State<Arc<App>>, mut request: Request) -> Response {
    let index = match check_request(&app, request.headers()) {
        Ok(index) => index,
        Err(rejection) => {
            tracing::debug!(?rejection, "запрос к MCP отклонён до обработки");
            return reject(rejection);
        }
    };
    request.headers_mut().remove(AUTHORIZATION);
    let Some(server) = app.clients.servers.get(index).cloned() else {
        return reject(Rejection::TokenUnknown);
    };
    if let Some(client) = app.clients.tokens.clients().nth(index) {
        tracing::debug!(client = %client.name, method = %request.method(), "запрос MCP");
    }
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::clone(&app.sessions),
        app.config.clone(),
    );
    service.handle(request).await.map(Body::new)
}

/// Почему запрос отклонён до MCP. Значения заголовков в ответ и в логи не попадают.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rejection {
    HostMissing,
    HostNotAllowed,
    OriginNotAllowed,
    TokenMissing,
    TokenMalformed,
    TokenUnknown,
}

/// Номер токена доступа запроса.
fn check_request(app: &App, headers: &HeaderMap) -> Result<usize, Rejection> {
    check_host(headers, &app.allowed_hosts)?;
    check_origin(headers, &app.allowed_origins)?;
    let token = bearer_token(headers)?;
    app.clients
        .tokens
        .find(token)
        .ok_or(Rejection::TokenUnknown)
}

/// Токен доступа из единственного заголовка `Authorization: Bearer <токен>`.
fn bearer_token(headers: &HeaderMap) -> Result<&str, Rejection> {
    let value = single_header(headers, &AUTHORIZATION)
        .map_err(|()| Rejection::TokenMalformed)?
        .ok_or(Rejection::TokenMissing)?;
    let (scheme, token) = value
        .trim()
        .split_once(' ')
        .ok_or(Rejection::TokenMalformed)?;
    let token = token.trim();
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.len() < MIN_TOKEN_LEN
        || token.len() > MAX_TOKEN_LEN
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Rejection::TokenMalformed);
    }
    Ok(token)
}

/// Значение заголовка, если он есть ровно один раз и это ASCII; `Err` — повтор или не ASCII.
fn single_header<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    value.to_str().map(Some).map_err(|_| ())
}

/// Хост и порт без скобок IPv6 и в нижнем регистре.
#[derive(Debug, PartialEq, Eq)]
struct Authority {
    host: String,
    port: Option<u16>,
}

fn normalize_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

fn parse_authority(value: &str) -> Option<Authority> {
    let authority = axum::http::uri::Authority::try_from(value.trim()).ok()?;
    Some(Authority {
        host: normalize_host(authority.host()),
        port: authority.port_u16(),
    })
}

/// Защита от DNS rebinding: имя в `Host` должно быть в списке. Запись без порта разрешает
/// любой порт, запись `имя:порт` — только этот порт. Те же правила у `rmcp`.
fn check_host(headers: &HeaderMap, allowed: &[String]) -> Result<(), Rejection> {
    let host = single_header(headers, &HOST)
        .ok()
        .flatten()
        .and_then(parse_authority)
        .ok_or(Rejection::HostMissing)?;
    let allowed = allowed.iter().any(|entry| {
        // `::1` без скобок не разбирается как authority: такие записи — имя без порта.
        let entry = parse_authority(entry).unwrap_or_else(|| Authority {
            host: normalize_host(entry.trim()),
            port: None,
        });
        entry.host == host.host && entry.port.is_none_or(|port| host.port == Some(port))
    });
    if allowed {
        Ok(())
    } else {
        Err(Rejection::HostNotAllowed)
    }
}

/// `Origin` браузера: (схема, хост, порт).
#[derive(Debug, PartialEq, Eq)]
struct Origin {
    scheme: String,
    host: String,
    port: Option<u16>,
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn parse_origin(value: &str) -> Option<Origin> {
    let uri = axum::http::Uri::try_from(value.trim()).ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let authority = uri.authority()?;
    let port = authority.port_u16().or_else(|| default_port(&scheme));
    Some(Origin {
        host: normalize_host(authority.host()),
        scheme,
        port,
    })
}

/// Запрос без `Origin` (обычный MCP-клиент, не браузер) проходит. С `Origin` — только если
/// он в списке: `схема://хост[:порт]` (без порта — порт схемы по умолчанию), `схема://хост:*`
/// (любой порт) или `null`.
fn check_origin(headers: &HeaderMap, allowed: &[String]) -> Result<(), Rejection> {
    let value = match single_header(headers, &ORIGIN) {
        Ok(None) => return Ok(()),
        Ok(Some(value)) => value.trim(),
        Err(()) => return Err(Rejection::OriginNotAllowed),
    };
    let matches = |entry: &String| {
        let entry = entry.trim();
        if entry.eq_ignore_ascii_case("null") || value.eq_ignore_ascii_case("null") {
            return entry.eq_ignore_ascii_case("null") && value.eq_ignore_ascii_case("null");
        }
        let Some(origin) = parse_origin(value) else {
            return false;
        };
        match entry.strip_suffix(":*") {
            Some(base) => parse_origin(base)
                .is_some_and(|base| base.scheme == origin.scheme && base.host == origin.host),
            None => parse_origin(entry) == Some(origin),
        }
    };
    if allowed.iter().any(matches) {
        Ok(())
    } else {
        Err(Rejection::OriginNotAllowed)
    }
}

fn reject(rejection: Rejection) -> Response {
    let (status, error, message) = match rejection {
        Rejection::HostMissing => (
            StatusCode::BAD_REQUEST,
            "bad_request",
            "missing or malformed Host header",
        ),
        Rejection::HostNotAllowed => (
            StatusCode::FORBIDDEN,
            "forbidden",
            "Host header is not allowed: the server operator can add this name to \
             `allowed_hosts` in the HTTP config file",
        ),
        Rejection::OriginNotAllowed => (
            StatusCode::FORBIDDEN,
            "forbidden",
            "Origin header is not allowed: the server operator can add it to \
             `allowed_origins` in the HTTP config file for this browser client",
        ),
        Rejection::TokenMissing => (
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing access token: send `Authorization: Bearer <access token>` with a token \
             from the server operator",
        ),
        Rejection::TokenMalformed => (
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "malformed Authorization header: expected exactly one `Authorization: Bearer \
             <access token>`",
        ),
        Rejection::TokenUnknown => (
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "unknown access token: ask the server operator for a valid one",
        ),
    };
    let mut response = json_response(
        status,
        serde_json::json!({ "error": error, "message": message }),
    );
    if status == StatusCode::UNAUTHORIZED {
        let suffix = match rejection {
            Rejection::TokenMalformed => ", error=\"invalid_request\"",
            Rejection::TokenUnknown => ", error=\"invalid_token\"",
            _ => "",
        };
        if let Ok(value) = HeaderValue::from_str(&format!("{CHALLENGE}{suffix}")) {
            response.headers_mut().insert(WWW_AUTHENTICATE, value);
        }
    }
    response
}

fn json_response(status: StatusCode, body: serde_json::Value) -> Response {
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body.to_string(),
    )
        .into_response()
}

// Тесты читают секрет из файла с правами Unix.
#[cfg(all(test, unix))]
mod tests;
