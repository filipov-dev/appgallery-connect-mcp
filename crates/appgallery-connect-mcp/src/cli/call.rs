//! `appgallery-connect-mcp call` — вызов инструментов сервера из консоли.
//!
//! Сервер собирается так же, как в `serve` (настройки профиля, одобрение на macOS), и
//! вызывается MCP-клиентом в этом же процессе ([`mcp_kit::call`]): проверка аргументов,
//! уровни доступа и вырезание секретов те же, что у агента. Если в профиле включены наборы
//! по запросу, доступны все наборы.

use std::process::ExitCode;

use anyhow::anyhow;
use appgallery_connect_api::KeyringStore;
use clap::Args;
use mcp_kit::approval;
use mcp_kit::call::{self, CallArgs, Session, TerminalIo};

use crate::cli::ProfileArg;
use crate::cli::serve::{ServeSettings, Setup};
use crate::clients::EXE_STEM;
use crate::profiles::{ProfileRepo, save_rotated_sign_in};

const CALL_HELP: &str = "\
Without TOOL, lists the tools the profile can use, with their access level. With TOOL and \
--schema, prints the input schema of the tool. Otherwise calls the tool and prints its result; \
the exit code is 1 when the tool returns an error.

Options go before the first argument of the tool: after it, everything is an argument of the \
tool (`appgallery-connect-mcp call --profile work --yes TOOL name=value`).

Arguments: `name=value` takes the type from the tool's schema (numbers, booleans, JSON arrays \
and objects; a comma-separated list for an array of strings), `name:=JSON` is always JSON, and \
--args takes all arguments as one JSON object (`-` reads it from stdin). Examples:
  appgallery-connect-mcp call list_app_ids packageName=com.example.app
  appgallery-connect-mcp call get_app_info appId=100000001 jq=.appInfo.releaseState
  appgallery-connect-mcp call api_request path=/api/publish/v2/app-info query:='{\"appId\": \"100000001\"}'

Settings: the same as for `serve`: access (approved on this Mac on macOS), directories, \
toolsets, limits and custom tools come from the profile and are changed with \
`appgallery-connect-mcp ui`. With toolsets on demand, every toolset is available. Destructive \
tools ask for confirmation unless --yes is given.";

#[derive(Debug, Clone, Args)]
#[command(after_help = CALL_HELP)]
pub struct CallCommand {
    #[command(flatten)]
    pub profile: ProfileArg,
    #[command(flatten)]
    pub call: CallArgs,
}

pub async fn run(args: CallCommand) -> anyhow::Result<ExitCode> {
    let repo = ProfileRepo::open_default()?;
    let approvals = approval::platform_store(EXE_STEM);
    let settings = ServeSettings::load(Some(&args.profile.profile), &repo, approvals.as_deref())?
        .for_console()?;
    settings.init_logging()?;
    let mut setup = Setup::load(&settings, &KeyringStore, &repo)?;
    settings.print_warning();
    // Новый refresh token входа пользователя (если HUAWEI ID его выдаст) — в хранилище.
    save_rotated_sign_in(&mut setup.config, &settings.name);
    let outcome = call_with(setup, &args.call, &mut TerminalIo::default()).await?;
    Ok(ExitCode::from(outcome.exit_code()))
}

/// Собирает сервер из `setup` и выполняет `call`. Отдельно от [`run`] для тестов.
pub async fn call_with(
    setup: Setup,
    args: &CallArgs,
    io: &mut dyn call::CallIo,
) -> anyhow::Result<call::CallOutcome> {
    let session = Session::start(setup.server()?)
        .await
        .map_err(|err| anyhow!(err))?;
    let outcome = call::run(&session, args, io).await;
    session.close().await;
    outcome.map_err(|err| anyhow!(err))
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use appgallery_connect_api::{CredentialStore, MemoryStore};
    use clap::Parser;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::profiles::ProfileSettings;
    use crate::testing::{TOKEN_PATH, credentials};

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        call: CallCommand,
    }

    fn parse(args: &[&str]) -> CallCommand {
        let mut argv = vec!["call"];
        argv.extend_from_slice(args);
        Wrapper::try_parse_from(argv).unwrap().call
    }

    #[derive(Default)]
    struct BufferIo {
        out: Vec<u8>,
        confirm: bool,
        asked: Vec<String>,
    }

    impl call::CallIo for BufferIo {
        fn out(&mut self) -> &mut dyn Write {
            &mut self.out
        }
        fn read_stdin(&mut self) -> io::Result<String> {
            Ok(String::new())
        }
        fn confirm(&mut self, question: &str) -> io::Result<bool> {
            self.asked.push(question.to_owned());
            Ok(self.confirm)
        }
    }

    /// Профиль `ci` во временном каталоге и учётные данные в памяти: настоящий keychain не
    /// трогаем.
    fn load_setup(
        args: &CallCommand,
        settings: ProfileSettings,
        api: &MockServer,
    ) -> (tempfile::TempDir, Setup) {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        repo.upsert("ci", settings).unwrap();
        let store = MemoryStore::new();
        store.set("ci", &credentials("call")).unwrap();
        let settings = ServeSettings::load(Some(&args.profile.profile), &repo, None)
            .unwrap()
            .for_console()
            .unwrap();
        let mut setup = Setup::load(&settings, &store, &repo).unwrap();
        setup.config.base_url = Some(api.uri());
        (dir, setup)
    }

    fn settings(write: bool, destructive: bool) -> ProfileSettings {
        ProfileSettings {
            allow_write: write,
            allow_destructive: destructive,
            // Наборы по запросу в профиле не мешают консоли.
            dynamic_toolsets: true,
            ..ProfileSettings::default()
        }
    }

    #[test]
    fn options_go_before_the_first_tool_argument() {
        let args = parse(&[
            "--profile",
            "ci",
            "--yes",
            "get_app_info",
            "appId=100000001",
        ]);
        assert_eq!(args.profile.profile, "ci");
        assert_eq!(args.call.tool.as_deref(), Some("get_app_info"));
        assert_eq!(args.call.params, ["appId=100000001"]);
        assert!(args.call.yes);
        let args = parse(&["get_app_info", "--yes", "appId=100000001", "--raw"]);
        assert!(args.call.yes && !args.call.raw);
        assert_eq!(args.call.params, ["appId=100000001", "--raw"]);
        // Настройки — только из профиля.
        for option in ["--allow-write", "--toolsets=all", "--timeout=5"] {
            assert!(
                Wrapper::try_parse_from(["call", option, "get_app_info"]).is_err(),
                "{option}"
            );
        }
    }

    #[tokio::test]
    async fn static_toolsets_of_the_profile_are_used() {
        let api = MockServer::start().await;
        let args = parse(&["--profile", "ci"]);
        let settings = ProfileSettings {
            toolsets: vec!["apps".into()],
            ..ProfileSettings::default()
        };
        let (_dir, setup) = load_setup(&args, settings, &api);
        let mut io = BufferIo::default();
        call_with(setup, &args.call, &mut io).await.unwrap();
        let list = String::from_utf8(io.out).unwrap();
        assert!(list.contains("get_app_info"), "{list}");
        assert!(!list.contains("list_reviews"), "{list}");
    }

    #[tokio::test]
    async fn lists_and_calls_tools_within_the_profile_access() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "call-token-0123456789abcdef",
                "expires_in": 172800
            })))
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/publish/v2/app-info"))
            .and(query_param("appId", "100000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ret": {"code": 0, "msg": "success"},
                "appInfo": {"defaultLang": "en-US"}
            })))
            .expect(1)
            .mount(&api)
            .await;

        let args = parse(&["--profile", "ci"]);
        let (_dir, setup) = load_setup(&args, settings(false, false), &api);
        let mut io = BufferIo::default();
        let outcome = call_with(setup, &args.call, &mut io).await.unwrap();
        assert_eq!(outcome.exit_code(), 0);
        let list = String::from_utf8(io.out).unwrap();
        assert!(list.contains("get_app_info"), "{list}");
        // Все наборы, но только чтение: инструментов записи нет, наборов по запросу тоже.
        assert!(list.contains("list_reviews"), "{list}");
        assert!(!list.contains("update_app_info"), "{list}");
        assert!(!list.contains("enable_toolset"), "{list}");

        let args = parse(&["--profile", "ci", "get_app_info", "appId=100000001"]);
        let (_dir, setup) = load_setup(&args, settings(false, false), &api);
        let mut io = BufferIo::default();
        call_with(setup, &args.call, &mut io).await.unwrap();
        let out = String::from_utf8(io.out).unwrap();
        assert!(out.contains("en-US"), "{out}");
        assert!(!out.contains("call-token"), "{out}");
    }

    #[tokio::test]
    async fn destructive_tools_ask_first() {
        let api = MockServer::start().await;
        let args = parse(&[
            "--profile",
            "ci",
            "delete_app_language_info",
            "appId=100000001",
            "lang=en-US",
        ]);
        let (_dir, setup) = load_setup(&args, settings(true, true), &api);
        let mut io = BufferIo::default();
        let err = call_with(setup, &args.call, &mut io).await.unwrap_err();
        assert!(
            err.to_string().contains("delete_app_language_info"),
            "{err}"
        );
        assert_eq!(io.asked.len(), 1);
        assert!(api.received_requests().await.unwrap().is_empty());
    }
}
