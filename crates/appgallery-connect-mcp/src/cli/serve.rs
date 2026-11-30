//! `appgallery-connect-mcp serve` — запуск MCP-сервера через stdio или HTTP
//! (`--http-config`, [`http_server`]: учётные данные на стороне сервера, клиенты приходят с
//! токенами доступа).
//!
//! stdout занят протоколом MCP, всё остальное (логи, ошибки запуска) — только в stderr.
//! Ошибка запуска (нет учётных данных, хранилище недоступно, неизвестный набор) возвращается
//! до начала протокола: в stdout ничего не пишется, код выхода ненулевой.
//!
//! Все настройки сервера через stdio — из профиля ([`ServeSettings`]): права (на macOS — в
//! пределах одобренных владельцем, [`mcp_kit::approval`]), наборы, файлы пользовательских
//! инструментов, таймаут, предел ответа и логи. Меняет их только
//! `appgallery-connect-mcp ui`. HTTP-режим настраивается своим файлом (см.
//! [`http_server`]). Учётные данные — только из системного хранилища по профилю; access
//! token выпускается лениво, при первом запросе к API, поэтому запуск и
//! `initialize`/`tools/list` обходятся без сети.
//!
//! Пользовательские инструменты (`tools.toml` рядом с `profiles.toml` и файлы
//! `tools_file`) загружаются и проверяются до начала протокола ([`crate::cli::tools`]).
//! Фильтры `jq` выполняются в дочернем процессе этого же бинарника
//! ([`crate::cli::jq_worker`]).
//!
//! Каталоги `allow_path` профиля разрешены для локальных файлов вместе с рабочим и
//! временным каталогом; несуществующий каталог — ошибка запуска. Секреты составных
//! инструментов — в отдельном сервисе системного хранилища (`KeyringVault`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use appgallery_connect_api::{
    AccessLevel, ApiClient, ClientConfig, CredentialStore, KeyringStore, KeyringVault,
};
use appgallery_connect_mcp_core::{
    AppGalleryServer, DEFAULT_PROFILE_NAME, FilePolicy, ServerOptions, Services, ToolRegistry,
    normalize_toolsets,
};
use clap::Args;
use mcp_kit::approval::{self, ApprovalState, ApprovalStore};
use mcp_kit::settings::ProfileConfig;
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use tracing_subscriber::EnvFilter;

use crate::cli::{jq_worker, tools};
use crate::clients::EXE_STEM;
use crate::profiles::{
    DEFAULT_PROFILE, PROFILE_ENV, ProfileRepo, ProfileSettings, load_profile_with,
    save_rotated_sign_in,
};

mod http_server;
mod secret_file;

/// Уровень логов в stderr, если не задан ни в настройках (`log_level`), ни в `RUST_LOG`.
const DEFAULT_LOG_LEVEL: &str = "warn";

#[derive(Debug, Clone, Args)]
#[command(after_help = "\
Settings: the access level, the extra directories (allow_path), toolsets, custom tools files, \
the request timeout, the response limit and the log level are settings of the profile; change \
them with `appgallery-connect-mcp ui` (tab 2, Settings) and restart the MCP client. \
`appgallery-connect-mcp auth status` shows the settings in effect.

Access: read-only by default. Write access registers tools that change data (app information, \
store listings, package and release settings); destructive access also registers tools whose \
effect reaches users or money or cannot be undone (submitting a version for review, phased \
releases and release time, public replies to reviews, products, prices and promotions, \
deleting data). On macOS, access above read-only takes effect only after the owner approved it \
on this Mac (`appgallery-connect-mcp ui` asks for Touch ID or the macOS password); without the \
approval the server runs read-only and says so in stderr. Tools above the access level are not \
registered at all: calling them explains which access they need.

Toolsets: without a choice in the profile the default toolsets are enabled: apps, releases, \
reviews; `appgallery-connect-mcp toolsets` lists all of them with tool counts. With toolsets \
on demand the server starts with only `api_search`, `api_request`, `list_toolsets`, \
`enable_toolset` and `disable_toolset` (plus the tools of the toolsets chosen in the profile); \
the agent enables the toolsets it needs, and the client is notified that the tool list \
changed. The access level does not change: enabled toolsets get only the tools the access \
allows.

Custom tools: the file tools.toml next to profiles.toml \
(~/.config/appgallery-connect-mcp/tools.toml) is always read when it exists; the profile can \
add more files. Each custom tool calls one operation with fixed arguments and an optional `jq` \
filter, and has the access level and the toolset of that operation; see \
`appgallery-connect-mcp tools check --help` for the format. A broken file stops the server \
before it starts.

Credentials: the API client ID and secret are read only from the system keychain (service \
`dev.filipov.appgallery-connect-mcp`) by profile; store them with `appgallery-connect-mcp auth \
login`. A profile signed in with `auth login --oauth` works as that HUAWEI ID user in the team \
of the profile instead: its OAuth client and refresh token are read from the same keychain. \
They are never read from environment variables, files or command-line arguments (the only \
exception is `secret_file` of HTTP mode, below). The region of the profile selects the API \
host. Access tokens are requested on the first API call and kept in memory only, so starting \
the server needs no network.

Responses: tools return the JSON response of the AppGallery Connect API. Huawei reports many \
errors with HTTP 200 and a non-zero result code; such responses are tool errors. Tools with a \
JSON response take an optional `jq` filter (jaq dialect), run in a separate process with an \
empty environment and a timeout. The response limit applies to the text returned to the agent \
(after the filter). Values that look like credentials \
(client secrets, tokens, signed URLs) are replaced with \"***\" in every response and error, \
and a note says so. The app secret is never returned; the app configuration file and \
temporary links to reports, certificates and profiles are hidden, and those tools take \
save_to: the server saves the file and returns its path and size.

Local files: file arguments of tools (files to upload, `save_to` of downloads) must be inside \
the working directory of the server, the temporary directory or an extra directory of the \
profile; existing files are never overwritten. Files are downloaded only from Huawei hosts.

Logs go to stderr only (stdout carries the MCP protocol). The level comes from the log level \
of the settings, otherwise from RUST_LOG, otherwise `warn`.

HTTP mode (--http-config): all settings come from the TOML file, and settings of a profile \
(access, toolsets, limits, custom tools, logs) are not used. The server listens on `listen` \
(default 127.0.0.1:8769) and serves MCP at /mcp (Streamable HTTP, stateless, JSON responses) \
and a health check at /health. Fields of the file: listen, allowed_hosts, allowed_origins, \
max_request_bytes (default 1048576), access (read, write or destructive; default read), \
toolsets, tools_file, allow_path, timeout, max_response_bytes, log_level, profile, \
secret_file, client_id, region and [[tokens]]. The credentials stay on the server: they come \
from the system keychain of `profile` (default `default`) or, in a container, from \
`secret_file` (a Docker or Kubernetes secret readable only by its owner, mode 0600 or 0400) \
with the client secret (then also set `client_id`) or with JSON {\"client_id\", \
\"client_secret\"}. `region` (cn, de, sg or ru) sets the site (default: the region of the \
profile; required with `secret_file` and no saved profile). With the credentials of a profile, \
the access and directories of the file must also be allowed for the profile and, on macOS, \
approved; with `secret_file` only the file sets them. Clients send an access token in \
`Authorization: Bearer <token>`; every [[tokens]] entry has name, sha256 (the SHA-256 of the \
token), access (not above the access of the file; default read) and toolsets (default: those \
of the file). Requests without a known token get HTTP 401. File arguments work only with the \
server directories of allow_path (relative paths start in the first one); without them tools \
that need a file are not registered. Requests must use a loopback Host, the `listen` address \
or one of allowed_hosts (a name for any port, or name:port); browser requests are rejected \
unless their Origin is in allowed_origins. Outside loopback, put the server behind a TLS \
reverse proxy.")]
pub struct ServeArgs {
    /// Profile with the credentials and the settings [default: default].
    #[arg(long, env = PROFILE_ENV)]
    pub profile: Option<String>,
    /// Serve MCP over HTTP instead of stdio, with the settings from this TOML file. The
    /// profile is a field of the file: do not combine with a profile.
    #[arg(long, value_name = "FILE")]
    pub http_config: Option<PathBuf>,
}

pub async fn run(args: ServeArgs) -> anyhow::Result<()> {
    if let Some(path) = &args.http_config {
        if args.profile.is_some() {
            bail!(
                "--http-config cannot be used with --profile or {PROFILE_ENV}: name the \
                 profile in the file (`profile = \"<name>\"`)"
            );
        }
        return http_server::run_from_file(path).await;
    }
    let repo = ProfileRepo::open_default()?;
    let approvals = approval::platform_store(EXE_STEM);
    let settings = ServeSettings::load(args.profile.as_deref(), &repo, approvals.as_deref())?;
    settings.init_logging()?;
    let mut setup = Setup::load(&settings, &KeyringStore, &repo)?;
    settings.print_warning();
    // Новый refresh token входа пользователя (если HUAWEI ID его выдаст) — в хранилище.
    save_rotated_sign_in(&mut setup.config, &settings.name);
    tracing::info!(
        profile = %settings.name,
        access = ?setup.options.max_access,
        toolsets = ?setup.options.toolsets,
        dynamic_toolsets = setup.options.dynamic_toolsets,
        custom_tools = setup.options.custom_tools.len(),
        "запуск MCP-сервера AppGallery Connect"
    );
    let server = setup.server()?;
    let running = server
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    running.waiting().await.context("MCP server task failed")?;
    Ok(())
}

/// Фильтр логов: из настроек (`log_level`), иначе `RUST_LOG`, иначе [`DEFAULT_LOG_LEVEL`].
fn log_filter(level: Option<&str>) -> anyhow::Result<EnvFilter> {
    match level {
        Some(level) => {
            EnvFilter::try_new(level).map_err(|err| anyhow!("invalid `log_level` `{level}`: {err}"))
        }
        None => {
            Ok(EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_LEVEL)))
        }
    }
}

/// Логи — только в stderr: stdout занят протоколом MCP.
fn init_logging(level: Option<&str>) -> anyhow::Result<()> {
    // Повторная инициализация (тесты) не ошибка: остаётся первый подписчик.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(log_filter(level)?)
        .try_init();
    Ok(())
}

/// Настройки профиля, с которыми работает сервер через stdio (`serve`, `call`, `ui`).
pub struct ServeSettings {
    pub name: String,
    /// Профиль, как он записан в `profiles.toml`.
    pub profile: ProfileSettings,
    /// Настройки сервера; права — действующие: записанные в профиле и одобренные (macOS).
    pub config: ProfileConfig,
    pub approval: ApprovalState,
    /// Предупреждение для stderr: права профиля урезаны до одобренных.
    pub warning: Option<String>,
}

impl ServeSettings {
    /// Читает настройки профиля; одобренные права — из `approvals` (`None` на платформах
    /// без одобрения). Учётные данные не читаются.
    pub fn load(
        profile: Option<&str>,
        repo: &ProfileRepo,
        approvals: Option<&dyn ApprovalStore>,
    ) -> anyhow::Result<Self> {
        let name = profile.unwrap_or(DEFAULT_PROFILE);
        let profile = repo.settings(name)?;
        let mut config = profile.config();
        let verified = approval::verify(approvals, name, &config.access)
            .with_context(|| settings_error(name))?;
        let warning = verified.warning(EXE_STEM, name);
        config.access = verified.effective;
        Ok(Self {
            name: name.to_owned(),
            profile,
            config,
            approval: verified.state,
            warning,
        })
    }

    /// Настройки для `call` и `ui`: включать наборы по запросу там некому.
    pub fn for_console(mut self) -> anyhow::Result<Self> {
        // Наборы профиля проверяются, даже если их заменяют все наборы.
        toolsets(&self.config.toolsets).with_context(|| settings_error(&self.name))?;
        self.config.toolsets = self.config.console_toolsets();
        self.config.dynamic_toolsets = false;
        Ok(self)
    }

    /// Что `serve` соберёт из этих настроек; ошибка — почему он не запустится.
    pub fn preview(&self, repo: &ProfileRepo) -> anyhow::Result<Preview> {
        Preview::new(&self.config, repo).with_context(|| settings_error(&self.name))
    }

    /// Настраивает логи процесса.
    pub fn init_logging(&self) -> anyhow::Result<()> {
        init_logging(self.config.limits.log_level.as_deref())
            .with_context(|| settings_error(&self.name))
    }

    /// Печатает предупреждение об урезанных правах в stderr.
    pub fn print_warning(&self) {
        if let Some(warning) = &self.warning {
            eprintln!("appgallery-connect-mcp: {warning}");
        }
    }
}

/// Начало сообщения об ошибке в настройках профиля.
fn settings_error(profile: &str) -> String {
    format!(
        "invalid settings of profile `{profile}` (change them with `appgallery-connect-mcp ui`)"
    )
}

/// Наборы из настроек; пусто — наборы по умолчанию (`None`).
fn toolsets(names: &[String]) -> anyhow::Result<Option<Vec<String>>> {
    let toolsets = normalize_toolsets(names).map_err(|err| anyhow!(err))?;
    Ok((!toolsets.is_empty()).then_some(toolsets))
}

/// Настройки ядра из общих настроек профиля или файла HTTP-режима. Неверная настройка —
/// ошибка: файл могли изменить руками. `user_tools` — `tools.toml` пользователя.
fn server_options(
    config: &ProfileConfig,
    user_tools: Option<&Path>,
) -> anyhow::Result<ServerOptions> {
    config.validate().map_err(|err| anyhow!(err))?;
    Ok(ServerOptions {
        max_access: api_level(config.access.level),
        toolsets: toolsets(&config.toolsets)?,
        dynamic_toolsets: config.dynamic_toolsets,
        custom_tools: tools::load(user_tools, &config.tools_file)?,
        jq: jq_worker::current_runner(),
        allowed_paths: config.access.allow_path.clone(),
        ..ServerOptions::default()
    })
}

/// Что сервер соберёт из настроек профиля.
pub struct Preview {
    pub options: ServerOptions,
    pub registry: ToolRegistry,
    pub files: FilePolicy,
}

impl Preview {
    /// Проверяет настройки профиля так же, как запуск `serve`, но без сети, учётных данных и
    /// одобрения. Права — из `config`, как есть.
    pub fn new(config: &ProfileConfig, repo: &ProfileRepo) -> anyhow::Result<Self> {
        log_filter(config.limits.log_level.as_deref())?;
        let options = server_options(config, Some(&tools::user_tools_file(repo)))?;
        let registry = ToolRegistry::new(&options).map_err(|err| anyhow!(err))?;
        let files =
            FilePolicy::with_defaults(&options.allowed_paths).map_err(|err| anyhow!(err))?;
        Ok(Self {
            options,
            registry,
            files,
        })
    }
}

/// Всё, что нужно для запуска сервера: настройки ядра и клиента API.
pub struct Setup {
    pub options: ServerOptions,
    pub config: ClientConfig,
}

impl Setup {
    /// Собирает сервер из настроек профиля и его учётных данных (из `store`).
    pub fn load(
        settings: &ServeSettings,
        store: &dyn CredentialStore,
        repo: &ProfileRepo,
    ) -> anyhow::Result<Self> {
        let name = &settings.name;
        // Настройки проверяются до обращения к хранилищу учётных данных.
        let options = server_options(&settings.config, Some(&tools::user_tools_file(repo)))
            .and_then(|options| {
                FilePolicy::new(&options.allowed_paths).map_err(|err| anyhow!(err))?;
                Ok(options)
            })
            .with_context(|| settings_error(name))?;
        let profile = load_profile_with(settings.profile.clone(), store, name)
            .with_context(|| format!("cannot load profile `{name}`"))?;
        // Проект без клиента в хранилище не мешает запуску: его операции объяснят агенту,
        // что делать.
        for problem in profile.project_problems.iter().chain(&profile.app_problems) {
            tracing::warn!("{problem}");
        }
        let mut config = profile.client_config();
        config.timeout = Duration::from_secs(settings.config.limits.timeout_secs());
        config.max_response_bytes = settings.config.limits.response_bytes();
        Ok(Self {
            options: ServerOptions {
                profile: Some(name.clone()),
                apps: profile.settings.apps,
                packages: profile.settings.packages,
                ..options
            },
            config,
        })
    }

    pub fn server(self) -> anyhow::Result<AppGalleryServer> {
        let api = ApiClient::new(self.config)
            .map_err(|err| anyhow!("cannot create the AppGallery Connect API client: {err}"))?;
        // Секреты составных инструментов — в отдельном сервисе системного хранилища,
        // записи профиля.
        let profile = self
            .options
            .profile
            .clone()
            .unwrap_or_else(|| DEFAULT_PROFILE_NAME.to_owned());
        let services = Services::new(api).with_vault(Arc::new(KeyringVault::new(profile)));
        AppGalleryServer::new(services, self.options).map_err(|err| anyhow!(err))
    }
}

/// Уровень доступа ядра по уровню из mcp-kit.
pub fn api_level(level: mcp_kit::AccessLevel) -> AccessLevel {
    match level {
        mcp_kit::AccessLevel::Read => AccessLevel::Read,
        mcp_kit::AccessLevel::Write => AccessLevel::Write,
        mcp_kit::AccessLevel::Destructive => AccessLevel::Destructive,
    }
}

/// Откуда берётся уровень логов, для `auth status`.
pub fn log_level_text(level: Option<&str>) -> String {
    level.map_or_else(
        || format!("RUST_LOG, otherwise {DEFAULT_LOG_LEVEL}"),
        str::to_owned,
    )
}

/// Состояние одобрения для `auth status`.
pub fn approval_text(state: &ApprovalState) -> String {
    match state {
        ApprovalState::NotRequired => {
            "not used on this platform (the roles of the API client limit the access)".to_owned()
        }
        ApprovalState::ReadOnly => "not needed (read-only)".to_owned(),
        ApprovalState::Approved => "approved on this Mac".to_owned(),
        ApprovalState::Missing => "not approved on this Mac".to_owned(),
        ApprovalState::Exceeds { approved } => {
            format!("only `{}` is approved on this Mac", approved.summary())
        }
        ApprovalState::Unavailable(reason) => format!("cannot read the keychain: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use appgallery_connect_api::{MemoryStore, Region};
    use mcp_kit::AccessLevel as Level;
    use mcp_kit::ProfileAccess;
    use mcp_kit::approval::testing::MemoryStore as Approvals;
    use rmcp::model::CallToolRequestParams;
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::testing::{client_id, credentials};

    fn settings(write: bool, destructive: bool, toolsets: &[&str]) -> ProfileSettings {
        ProfileSettings {
            region: Region::Ru,
            apps: vec!["100000001".into()],
            packages: vec!["com.example.app".into()],
            allow_write: write,
            allow_destructive: destructive,
            toolsets: toolsets.iter().map(|s| (*s).to_owned()).collect(),
            ..ProfileSettings::default()
        }
    }

    /// Временный каталог профилей и хранилище в памяти: настоящий keychain не трогаем.
    fn fixture(
        settings: Option<ProfileSettings>,
        with_credentials: bool,
    ) -> (tempfile::TempDir, ProfileRepo, MemoryStore) {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        if let Some(settings) = settings {
            repo.upsert("ci", settings).unwrap();
        }
        let store = MemoryStore::new();
        if with_credentials {
            store.set("ci", &credentials("serve")).unwrap();
        }
        (dir, repo, store)
    }

    fn load(repo: &ProfileRepo, approvals: Option<&dyn ApprovalStore>) -> ServeSettings {
        ServeSettings::load(Some("ci"), repo, approvals).unwrap()
    }

    /// Сервер из настроек профиля `ci`, как при запуске `serve`.
    fn try_setup(repo: &ProfileRepo, store: &MemoryStore) -> anyhow::Result<Setup> {
        Setup::load(&load(repo, None), store, repo)
    }

    fn setup_error(repo: &ProfileRepo, store: &MemoryStore) -> String {
        format!("{:#}", try_setup(repo, store).err().unwrap())
    }

    /// Имена инструментов, с которыми стартует сервер профиля `ci`.
    fn tool_names(repo: &ProfileRepo) -> Vec<String> {
        let preview = load(repo, None).preview(repo).unwrap();
        let mut names: Vec<String> = preview
            .registry
            .iter()
            .map(|tool| tool.tool.name.to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn defaults() {
        let (_dir, repo, store) = fixture(None, true);
        let setup = try_setup(&repo, &store).unwrap();
        assert_eq!(setup.options.profile.as_deref(), Some("ci"));
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert_eq!(setup.options.toolsets, None);
        assert!(!setup.options.dynamic_toolsets && setup.options.allowed_paths.is_empty());
        assert_eq!(setup.config.timeout, Duration::from_secs(60));
        assert_eq!(setup.config.max_response_bytes, 262_144);

        let settings = ServeSettings::load(None, &repo, None).unwrap();
        assert_eq!(settings.name, DEFAULT_PROFILE);
        assert!(ServeSettings::load(Some("bad name"), &repo, None).is_err());
    }

    #[test]
    fn settings_come_from_the_profile() {
        let (_dir, repo, store) = fixture(Some(settings(true, true, &["listing"])), true);
        let options = try_setup(&repo, &store).unwrap().options;
        assert_eq!(options.max_access, AccessLevel::Destructive);
        assert_eq!(options.toolsets, Some(vec!["listing".to_owned()]));
        assert_eq!(options.apps, ["100000001"]);
        assert_eq!(options.packages, ["com.example.app"]);
        assert!(!options.dynamic_toolsets);

        repo.upsert("ci", settings(true, false, &["apps", " reviews"]))
            .unwrap();
        let options = try_setup(&repo, &store).unwrap().options;
        assert_eq!(options.max_access, AccessLevel::Write);
        assert_eq!(
            options.toolsets,
            Some(vec!["apps".to_owned(), "reviews".to_owned()])
        );

        repo.upsert("ci", settings(false, false, &["all"])).unwrap();
        assert_eq!(
            try_setup(&repo, &store)
                .unwrap()
                .options
                .toolsets
                .unwrap()
                .len(),
            appgallery_connect_api::spec::toolsets().len()
        );

        repo.upsert(
            "ci",
            ProfileSettings {
                timeout: Some(5),
                max_response_bytes: Some(1000),
                dynamic_toolsets: true,
                ..settings(false, false, &[])
            },
        )
        .unwrap();
        let setup = try_setup(&repo, &store).unwrap();
        assert_eq!(setup.config.timeout, Duration::from_secs(5));
        assert_eq!(setup.config.max_response_bytes, 1000);
        assert!(setup.options.dynamic_toolsets);
        assert_eq!(setup.options.toolsets, None);
    }

    #[test]
    fn wrong_settings_stop_the_start_and_the_preview() {
        let (dir, repo, store) = fixture(None, true);
        let broken = dir.path().join("broken.toml");
        std::fs::write(
            &broken,
            "[[tools]]\nname = \"x\"\ndescription = \"d\"\noperation = \"nope\"\n",
        )
        .unwrap();
        let base = || settings(false, false, &[]);
        for (saved, expected) in [
            (settings(false, false, &["nope"]), "unknown toolset `nope`"),
            (
                ProfileSettings {
                    timeout: Some(0),
                    ..base()
                },
                "timeout",
            ),
            (
                ProfileSettings {
                    max_response_bytes: Some(0),
                    ..base()
                },
                "max_response_bytes",
            ),
            (
                ProfileSettings {
                    tools_file: vec![broken.clone()],
                    ..base()
                },
                "broken.toml: tool `x`: unknown operation",
            ),
        ] {
            repo.upsert("ci", saved).unwrap();
            for err in [
                setup_error(&repo, &store),
                // Настройки проверяются до чтения учётных данных.
                setup_error(&repo, &MemoryStore::new()),
                format!("{:#}", load(&repo, None).preview(&repo).err().unwrap()),
            ] {
                assert!(err.contains(expected), "{err}");
                assert!(err.contains("settings of profile `ci`"), "{err}");
                assert!(err.contains("appgallery-connect-mcp ui"), "{err}");
            }
        }

        repo.upsert(
            "ci",
            ProfileSettings {
                log_level: Some("no such=filter=".into()),
                ..base()
            },
        )
        .unwrap();
        let settings = load(&repo, None);
        for err in [
            settings.init_logging().unwrap_err(),
            settings.preview(&repo).err().unwrap(),
        ] {
            assert!(format!("{err:#}").contains("`log_level`"), "{err:#}");
        }
    }

    #[test]
    fn log_level_of_the_settings_wins() {
        assert_eq!(log_filter(Some("debug")).unwrap().to_string(), "debug");
        assert!(log_filter(None).is_ok());
    }

    #[test]
    fn directories_of_the_profile_are_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let extra = dir.path().join("builds");
        std::fs::create_dir(&extra).unwrap();
        let saved = |path: PathBuf| ProfileSettings {
            allow_path: vec![path],
            ..settings(false, false, &[])
        };
        let (_profiles, repo, store) = fixture(Some(saved(extra.clone())), true);
        let setup = try_setup(&repo, &store).unwrap();
        let extra = extra.canonicalize().unwrap();
        assert_eq!(setup.options.allowed_paths, std::slice::from_ref(&extra));
        let server = setup.server().unwrap();
        assert!(server.files().roots().contains(&extra));

        // Несуществующий каталог — ошибка запуска, а не молча пустой список.
        repo.upsert("ci", saved(dir.path().join("missing")))
            .unwrap();
        let err = ServeSettings::load(Some("ci"), &repo, None)
            .and_then(|settings| Setup::load(&settings, &store, &repo))
            .err()
            .unwrap();
        let err = format!("{err:#}");
        assert!(err.contains("settings of profile `ci`"), "{err}");
        assert!(err.contains("missing"), "{err}");
    }

    #[test]
    fn unapproved_access_runs_read_only_with_a_warning() {
        let (dir, repo, store) = fixture(None, true);
        let extra = dir.path().canonicalize().unwrap();
        repo.upsert(
            "ci",
            ProfileSettings {
                allow_path: vec![extra.clone()],
                ..settings(true, true, &[])
            },
        )
        .unwrap();
        let approvals = Approvals::default();
        let loaded = load(&repo, Some(&approvals));
        let warning = loaded.warning.as_deref().unwrap();
        assert!(warning.contains("not approved on this Mac"), "{warning}");
        assert!(warning.contains("appgallery-connect-mcp ui"), "{warning}");
        assert_eq!(loaded.approval, ApprovalState::Missing);
        assert_eq!(approval_text(&loaded.approval), "not approved on this Mac");
        let setup = Setup::load(&loaded, &store, &repo).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert!(setup.options.allowed_paths.is_empty());
        // `call` и `ui` получают те же права.
        let console = load(&repo, Some(&approvals)).for_console().unwrap();
        assert_eq!(console.config.access, ProfileAccess::read_only());

        approvals
            .save("ci", &ProfileAccess::new(Level::Write, vec![]))
            .unwrap();
        let loaded = load(&repo, Some(&approvals));
        assert!(
            approval_text(&loaded.approval).contains("only `write` is approved"),
            "{:?}",
            loaded.approval
        );
        assert!(loaded.warning.is_some());
        let setup = Setup::load(&loaded, &store, &repo).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Write);
        assert!(setup.options.allowed_paths.is_empty());

        approvals
            .save(
                "ci",
                &ProfileAccess::new(Level::Destructive, vec![extra.clone()]),
            )
            .unwrap();
        let loaded = load(&repo, Some(&approvals));
        assert_eq!(loaded.warning, None);
        let setup = Setup::load(&loaded, &store, &repo).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Destructive);
        assert_eq!(setup.options.allowed_paths, [extra]);
    }

    #[test]
    fn toolsets_on_demand_start_with_the_toolsets_of_the_profile() {
        let (_dir, repo, _store) = fixture(None, false);
        let save = |dynamic_toolsets, toolsets: &[&str]| {
            repo.upsert(
                "ci",
                ProfileSettings {
                    dynamic_toolsets,
                    ..settings(false, false, toolsets)
                },
            )
            .unwrap();
        };
        save(true, &[]);
        assert_eq!(
            tool_names(&repo),
            [
                "api_request",
                "api_search",
                "disable_toolset",
                "enable_toolset",
                "list_toolsets"
            ]
        );
        save(true, &["reviews"]);
        let names = tool_names(&repo);
        assert!(names.iter().any(|n| n == "list_reviews"), "{names:?}");
        assert!(names.iter().any(|n| n == "enable_toolset"), "{names:?}");
        save(false, &[]);
        let names = tool_names(&repo);
        assert!(names.iter().any(|n| n == "get_app_info"), "{names:?}");
        assert!(!names.iter().any(|n| n == "enable_toolset"), "{names:?}");
    }

    #[test]
    fn console_gets_all_toolsets_of_a_profile_with_toolsets_on_demand() {
        let load_console = |dynamic, toolsets: &[&str]| {
            let (_dir, repo, _store) = fixture(
                Some(ProfileSettings {
                    dynamic_toolsets: dynamic,
                    ..settings(false, false, toolsets)
                }),
                false,
            );
            load(&repo, None)
                .for_console()
                .map(|settings| settings.config)
        };
        let config = load_console(true, &["apps"]).unwrap();
        assert!(!config.dynamic_toolsets);
        assert_eq!(config.toolsets, ["all"]);
        let config = load_console(false, &["apps"]).unwrap();
        assert_eq!(config.toolsets, ["apps"]);
        // Неизвестный набор — ошибка, даже если включены все.
        let err = load_console(true, &["nope"]).unwrap_err();
        assert!(format!("{err:#}").contains("unknown toolset `nope`"));
    }

    #[test]
    fn custom_tools_are_loaded_from_the_config_dir_and_the_profile() {
        let (dir, repo, store) = fixture(Some(settings(false, false, &[])), true);
        let count =
            |repo: &ProfileRepo| try_setup(repo, &store).unwrap().options.custom_tools.len();
        assert_eq!(count(&repo), 0);
        let user = tools::user_tools_file(&repo);
        std::fs::write(&user, tools::tests::SAMPLE).unwrap();
        assert_eq!(count(&repo), 2);

        std::fs::remove_file(&user).unwrap();
        let mine = dir.path().join("mine.toml");
        std::fs::write(&mine, tools::tests::SAMPLE).unwrap();
        repo.upsert(
            "ci",
            ProfileSettings {
                tools_file: vec![mine],
                ..settings(false, false, &[])
            },
        )
        .unwrap();
        assert_eq!(count(&repo), 2);
    }

    #[tokio::test]
    async fn http_config_cannot_be_used_with_a_profile() {
        let start = |profile: Option<&str>| {
            run(ServeArgs {
                profile: profile.map(str::to_owned),
                http_config: Some("/no/http.toml".into()),
            })
        };
        let err = format!("{:#}", start(Some("ci")).await.unwrap_err());
        assert!(
            err.contains("--profile or APPGALLERY_CONNECT_MCP_PROFILE"),
            "{err}"
        );
        let err = format!("{:#}", start(None).await.unwrap_err());
        assert!(err.contains("/no/http.toml"), "{err}");
    }

    #[test]
    fn project_clients_come_from_the_profile() {
        let saved = ProfileSettings {
            projects: vec!["100".into(), "200".into()],
            ..settings(false, false, &[])
        };
        let (_dir, repo, store) = fixture(Some(saved), true);
        store
            .set_project("ci", "100", &credentials("project"))
            .unwrap();
        // Клиент проекта без записи не мешает запуску; найденный — в настройках клиента API.
        let setup = try_setup(&repo, &store).unwrap();
        assert_eq!(setup.config.projects.len(), 1);
        assert_eq!(setup.config.projects[0].project_id(), "100");
        assert_eq!(setup.config.profile.as_deref(), Some("ci"));
    }

    #[test]
    fn setup_requires_credentials() {
        let (_dir, repo, store) = fixture(Some(settings(false, false, &[])), false);
        let text = setup_error(&repo, &store);
        assert!(text.contains("cannot load profile `ci`"), "{text}");
        assert!(text.contains("auth login --profile ci"), "{text}");
    }

    #[tokio::test]
    async fn serves_tools_from_profile() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/oauth2/v1/token"))
            .and(body_partial_json(json!({
                "grant_type": "client_credentials",
                "client_id": client_id("serve"),
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "served-token-0123456789abcdef",
                "expires_in": 172800
            })))
            .expect(1)
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/publish/v2/app-info"))
            .and(query_param("appId", "100000001"))
            .and(header("client_id", client_id("serve").as_str()))
            .and(header(
                "authorization",
                "Bearer served-token-0123456789abcdef",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ret": {"code": 0, "msg": "success"},
                "appInfo": {"defaultLang": "en-US", "releaseState": 0}
            })))
            .expect(1)
            .mount(&api)
            .await;

        let (_dir, repo, store) = fixture(Some(settings(false, false, &[])), true);
        let mut setup = try_setup(&repo, &store).unwrap();
        // Запуск не обращается к сети: токен ещё не запрошен.
        assert_eq!(api.received_requests().await.unwrap().len(), 0);
        setup.config.base_url = Some(api.uri());
        let server = setup.server().unwrap();

        let (server_io, client_io) = tokio::io::duplex(1024 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();

        let info = client.peer_info().unwrap();
        assert_eq!(
            info.server_info.as_ref().map(|s| s.name.as_str()),
            Some("agc-ci")
        );
        let instructions = info.instructions.as_deref().unwrap();
        assert!(
            instructions.contains("auth login --profile ci"),
            "{instructions}"
        );
        assert!(instructions.contains("`100000001`"), "{instructions}");
        let tools = client.list_all_tools().await.unwrap();
        assert!(tools.iter().any(|t| t.name == "get_app_info"));
        assert!(
            tools
                .iter()
                .all(|t| t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true))
        );

        let result = client
            .call_tool(
                CallToolRequestParams::new("get_app_info")
                    .with_arguments(json!({"appId": "100000001"}).as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{result:?}");
        let text = serde_json::to_string(&result.content).unwrap();
        assert!(text.contains("en-US"), "{text}");
        assert!(!text.contains("served-token"), "{text}");

        client.cancel().await.unwrap();
        handle.await.unwrap();
    }

    /// Профиль со входом пользователя: сервер шлёт `oauth2Token` и `teamId`, а операции
    /// только для API-клиента отклоняет до запроса.
    #[tokio::test]
    async fn user_sign_in_profile_serves_as_the_user_of_its_team() {
        use crate::profiles::ProfileKind;
        use crate::testing::{mount_user_sign_in, sign_in, user_access_token};
        use appgallery_connect_api::OAuthEndpoints;

        let api = MockServer::start().await;
        mount_user_sign_in(&api, "serve", json!([])).await;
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

        let (_dir, repo, store) = fixture(
            Some(ProfileSettings {
                kind: ProfileKind::Oauth,
                team_id: Some("5100".into()),
                ..settings(false, false, &[])
            }),
            false,
        );
        let text = setup_error(&repo, &store);
        assert!(text.contains("auth login --oauth --profile ci"), "{text}");
        store.set_oauth("ci", &sign_in("serve")).unwrap();

        let mut setup = try_setup(&repo, &store).unwrap();
        assert!(setup.config.credentials.is_none());
        let session = setup.config.oauth.as_mut().unwrap();
        assert_eq!(session.team_id.as_deref(), Some("5100"));
        session.endpoints = OAuthEndpoints::huawei()
            .with_token_url(&format!("{}/oauth2/v3/token", api.uri()))
            .unwrap();
        setup.config.base_url = Some(api.uri());
        // Запуск не обращается к сети.
        assert_eq!(api.received_requests().await.unwrap().len(), 0);
        let server = setup.server().unwrap();

        let (server_io, client_io) = tokio::io::duplex(1024 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();
        let instructions = client.peer_info().unwrap().instructions.clone().unwrap();
        assert!(instructions.contains("team `5100`"), "{instructions}");

        let call = |name: &str, args: serde_json::Value| {
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone())
        };
        let result = client
            .call_tool(call("get_app_info", json!({"appId": "100000001"})))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{result:?}");
        let text = serde_json::to_string(&result.content).unwrap();
        assert!(text.contains("en-US"), "{text}");
        assert!(!text.contains(&user_access_token()), "{text}");

        let result = client
            .call_tool(call(
                "list_reviews",
                json!({
                    "appId": "100000001",
                    "countries": "RU",
                    "beginTime": 1_700_000_000_000_i64,
                    "endTime": 1_700_100_000_000_i64
                }),
            ))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = serde_json::to_string(&result.content).unwrap();
        assert!(text.contains("API client"), "{text}");
        // Отзывы не запрашивались: кроме входа и сведений о приложении запросов нет.
        let paths: Vec<String> = api
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| r.url.path().to_owned())
            .collect();
        assert_eq!(paths, ["/oauth2/v3/token", "/api/publish/v2/app-info"]);

        client.cancel().await.unwrap();
        handle.await.unwrap();
    }

    /// Клиент, который ждёт `notifications/tools/list_changed`.
    #[derive(Clone, Default)]
    struct ListChanged(std::sync::Arc<tokio::sync::Notify>);

    impl rmcp::ClientHandler for ListChanged {
        async fn on_tool_list_changed(
            &self,
            _context: rmcp::service::NotificationContext<rmcp::RoleClient>,
        ) {
            self.0.notify_one();
        }
    }

    #[tokio::test]
    async fn dynamic_session_enables_toolsets_with_custom_tools_and_jq() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/oauth2/v1/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "dynamic-token-0123456789abcdef",
                "expires_in": 172800
            })))
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/publish/v2/app-info"))
            .and(query_param("appId", "100000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ret": {"code": 0, "msg": "success"},
                "languages": [
                    {"lang": "en-US", "appName": "Demo"},
                    {"lang": "ru-RU", "appName": "Demo RU"}
                ]
            })))
            .expect(2)
            .mount(&api)
            .await;

        let (_dir, repo, store) = fixture(
            Some(ProfileSettings {
                dynamic_toolsets: true,
                ..settings(false, false, &[])
            }),
            true,
        );
        let user_file = tools::user_tools_file(&repo);
        std::fs::create_dir_all(user_file.parent().unwrap()).unwrap();
        std::fs::write(&user_file, tools::tests::SAMPLE).unwrap();
        let mut setup = try_setup(&repo, &store).unwrap();
        assert!(setup.options.dynamic_toolsets);
        setup.config.base_url = Some(api.uri());
        // Бинарника с `jq-worker` у модульного теста нет: фильтр — в потоке. Отдельный
        // процесс проверяет `tests/jq_worker.rs` на настоящем бинарнике.
        setup.options.jq = appgallery_connect_mcp_core::JqRunner::in_process();
        let server = setup.server().unwrap();

        let (server_io, client_io) = tokio::io::duplex(1024 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let handler = ListChanged::default();
        let client = handler.clone().serve(client_io).await.unwrap();
        let names = |tools: Vec<rmcp::model::Tool>| -> Vec<String> {
            let mut names: Vec<String> = tools.into_iter().map(|t| t.name.to_string()).collect();
            names.sort();
            names
        };
        assert_eq!(
            names(client.list_all_tools().await.unwrap()),
            [
                "api_request",
                "api_search",
                "disable_toolset",
                "enable_toolset",
                "list_toolsets"
            ]
        );
        let call = |name: &str, args: serde_json::Value| {
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone())
        };
        let result = client
            .call_tool(call("enable_toolset", json!({"toolset": "apps,listing"})))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{result:?}");
        tokio::time::timeout(Duration::from_secs(5), handler.0.notified())
            .await
            .unwrap();
        let tools = names(client.list_all_tools().await.unwrap());
        assert!(tools.iter().any(|n| n == "get_app_info"), "{tools:?}");
        // Пользовательский инструмент набора `apps` включился вместе с ним; инструменты
        // записи (`listing`, `rename_main_app`) — нет: уровень доступа не меняется.
        assert!(tools.iter().any(|n| n == "main_app_languages"), "{tools:?}");
        assert!(!tools.iter().any(|n| n == "update_app_info"), "{tools:?}");
        assert!(!tools.iter().any(|n| n == "rename_main_app"), "{tools:?}");

        let result = client
            .call_tool(call(
                "get_app_info",
                json!({"appId": "100000001", "jq": "[.languages[].lang]"}),
            ))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{result:?}");
        let text = serde_json::to_string(&result.content).unwrap();
        assert!(text.contains(r#"[\"en-US\",\"ru-RU\"]"#), "{text}");
        let result = client
            .call_tool(call("main_app_languages", json!({"jq": ".[1].appName"})))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{result:?}");
        let text = serde_json::to_string(&result.content).unwrap();
        assert!(text.contains("Demo RU"), "{text}");

        client.cancel().await.unwrap();
        handle.await.unwrap();
    }
}
