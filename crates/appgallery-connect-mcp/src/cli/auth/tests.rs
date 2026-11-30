//! Сценарии `auth login`, `auth status` и `auth logout` с хранилищем в памяти, файлом
//! профилей во временном каталоге и методом получения токена на `wiremock`. Системный
//! keychain и сеть не используются; учётные данные выдуманы и собраны из частей.

use std::fs;
use std::path::Path;

use appgallery_connect_api::{
    ApiClientCredentials, MemoryStore, OAuthCredentials, Region, StoreError,
};
use mcp_kit::approval::testing::MemoryStore as Approvals;
use mcp_kit::settings::{Limits, ProfileConfig};
use mcp_kit::{AccessLevel, ProfileAccess};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::profiles::DEFAULT_PROFILE;
use crate::testing::{
    TOKEN_PATH, access_token, client_id, client_secret, credentials, token_server,
};
use crate::ui::testing::ScriptedUi;

fn args(profile: &str) -> LoginArgs {
    LoginArgs {
        profile: ProfileArg {
            profile: profile.into(),
        },
        region: None,
        client_id: None,
        secret_file: None,
        secret_stdin: false,
        default_apps: Vec::new(),
        default_packages: Vec::new(),
        no_verify: false,
        oauth: false,
        oauth_client_id: None,
        team_id: None,
        oauth_scopes: Vec::new(),
        redirect_uri: None,
        no_browser: false,
        secret_argument: None,
        stray: Vec::new(),
    }
}

fn status_args(profile: Option<&str>, check: bool) -> StatusArgs {
    StatusArgs {
        profile: profile.map(str::to_owned),
        check,
    }
}

struct Setup {
    dir: tempfile::TempDir,
    repo: ProfileRepo,
    store: MemoryStore,
}

impl Setup {
    /// Файл с секретом `text` во временном каталоге.
    fn secret_file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::write(&path, text).unwrap();
        path
    }
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let repo = ProfileRepo::in_dir(dir.path().join("config"));
    Setup {
        dir,
        repo,
        store: MemoryStore::new(),
    }
}

/// Нет ли в тексте секрета, полного идентификатора клиента и токена.
fn assert_clean(text: &str, tag: &str) {
    assert!(!text.contains(&client_secret(tag)), "{text}");
    assert!(!text.contains(&client_id(tag)), "{text}");
    assert!(!text.contains(&access_token()), "{text}");
}

#[tokio::test]
async fn login_status_logout() {
    let s = setup();
    let expected = credentials("7248");
    let server = token_server(&expected).await;
    let verifier = Verifier::with_base_url(&server.uri());

    // Пробелы и перевод строки вокруг значений обрезаются.
    let secret_file = s.secret_file("secret.txt", &format!("  {}\n", client_secret("7248")));
    let login_args = LoginArgs {
        region: Some(Region::Ru),
        client_id: Some(format!(" {} ", client_id("7248"))),
        secret_file: Some(secret_file.clone()),
        default_apps: vec!["100000001".into(), " 100000002".into()],
        default_packages: vec!["com.example.app".into()],
        ..args("work")
    };
    let mut ui = ScriptedUi::default();
    login(
        &s.store,
        &s.repo,
        Some(&verifier),
        &mut ui,
        &login_args,
        SecretSource::File(&secret_file),
    )
    .await
    .unwrap();
    let out = ui.text();
    assert!(ui.questions.is_empty(), "{:?}", ui.questions);
    assert!(out.contains("Region: ru (Russia"), "{out}");
    assert!(out.contains("Client ID: 10***48."), "{out}");
    assert!(out.contains("Credentials work"), "{out}");
    assert!(out.contains("API client credentials saved"), "{out}");
    assert_clean(&out, "7248");
    assert_eq!(s.store.get("work").unwrap(), expected);
    // Файл секрета не удаляется и не запоминается.
    assert!(secret_file.exists());

    let saved = s.repo.get("work").unwrap().unwrap();
    assert_eq!(saved.region, Region::Ru);
    assert_eq!(saved.apps, ["100000001", "100000002"]);
    assert_eq!(saved.packages, ["com.example.app"]);
    // Новый профиль: только чтение, наборы по запросу.
    assert_eq!(saved.config(), ProfileSettings::new_profile().config());
    assert_eq!(saved.config().access, ProfileAccess::read_only());
    let file = fs::read_to_string(s.repo.path()).unwrap();
    assert_clean(&file, "7248");
    assert!(!file.contains("secret"), "{file}");
    assert!(!file.contains(&secret_file.display().to_string()), "{file}");

    let mut ui = ScriptedUi::default();
    status(
        &s.store,
        &s.repo,
        None,
        Some(&verifier),
        &mut ui,
        &status_args(Some("work"), true),
    )
    .await
    .unwrap();
    let out = ui.text();
    assert!(out.contains("Keychain:     available"), "{out}");
    assert!(out.contains("Profile:      work"), "{out}");
    assert!(out.contains("Region:       ru (Russia"), "{out}");
    assert!(out.contains("Client ID:    10***48"), "{out}");
    assert!(out.contains("Credentials:  stored"), "{out}");
    assert!(out.contains("Check:        ok"), "{out}");
    assert!(out.contains("Default apps: 100000001, 100000002"), "{out}");
    assert!(out.contains("Access:       read"), "{out}");
    assert!(out.contains("Toolsets:     on demand"), "{out}");
    assert_clean(&out, "7248");

    // Без --check — без запроса.
    let before = server.received_requests().await.unwrap().len();
    let mut ui = ScriptedUi::default();
    status(
        &s.store,
        &s.repo,
        None,
        None,
        &mut ui,
        &status_args(None, false),
    )
    .await
    .unwrap();
    assert!(
        ui.text().contains("Check:        not checked"),
        "{}",
        ui.text()
    );
    assert_eq!(server.received_requests().await.unwrap().len(), before);

    let mut ui = ScriptedUi::default();
    logout(
        &s.store,
        &s.repo,
        None,
        &Verifier::new(),
        &mut ui,
        "work",
        false,
    )
    .await
    .unwrap();
    assert!(ui.text().contains("removed from the system keychain"));
    assert!(ui.text().contains("Profile `work` removed"));
    assert!(!s.store.contains("work").unwrap());
    assert_eq!(s.repo.get("work").unwrap(), None);

    // После выхода профиля нет: статус по имени — не готов, без имени — профилей нет.
    let mut ui = ScriptedUi::default();
    let err = status(
        &s.store,
        &s.repo,
        None,
        Some(&verifier),
        &mut ui,
        &status_args(Some("work"), true),
    )
    .await
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("no API client credentials"), "{text}");
    assert!(text.contains("auth login --profile work"), "{text}");
    assert!(ui.text().contains("Check:        skipped"), "{}", ui.text());
    let err = status(
        &s.store,
        &s.repo,
        None,
        None,
        &mut ScriptedUi::default(),
        &status_args(None, false),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("no profiles yet"), "{err}");
}

#[tokio::test]
async fn second_login_replaces_the_credentials() {
    let s = setup();
    let first = s.secret_file("first.txt", &client_secret("0001"));
    let first_args = LoginArgs {
        client_id: Some(client_id("0001")),
        region: Some(Region::Sg),
        default_apps: vec!["100000001".into()],
        no_verify: true,
        ..args(DEFAULT_PROFILE)
    };
    let mut ui = ScriptedUi::default();
    login(
        &s.store,
        &s.repo,
        None,
        &mut ui,
        &first_args,
        SecretSource::File(&first),
    )
    .await
    .unwrap();
    assert!(ui.text().contains("Skipping the check"), "{}", ui.text());
    assert_eq!(s.store.get(DEFAULT_PROFILE).unwrap(), credentials("0001"));

    // Второй вход: новые учётные данные, регион и приложения из профиля сохраняются.
    let replacement = credentials("0002");
    let server = token_server(&replacement).await;
    let second = s.secret_file("second.txt", &client_secret("0002"));
    let second_args = LoginArgs {
        client_id: Some(client_id("0002")),
        ..args(DEFAULT_PROFILE)
    };
    let mut ui = ScriptedUi::default();
    login(
        &s.store,
        &s.repo,
        Some(&Verifier::with_base_url(&server.uri())),
        &mut ui,
        &second_args,
        SecretSource::File(&second),
    )
    .await
    .unwrap();
    let out = ui.text();
    assert!(out.contains("Region: sg (Singapore"), "{out}");
    assert!(!out.contains("Pass --region"), "{out}");
    assert!(out.contains("API client credentials replaced"), "{out}");
    assert_eq!(s.store.get(DEFAULT_PROFILE).unwrap(), replacement);
    let saved = s.repo.get(DEFAULT_PROFILE).unwrap().unwrap();
    assert_eq!(saved.region, Region::Sg);
    assert_eq!(saved.apps, ["100000001"]);
}

#[tokio::test]
async fn asks_in_the_terminal_or_reads_stdin() {
    let s = setup();
    // В терминале: идентификатор видимым вопросом, секрет — скрытым.
    let id = format!("  {}  ", client_id("1111"));
    let secret = format!(" {}\n", client_secret("1111"));
    let mut ui = ScriptedUi::answering(&[&id], &[&secret]);
    login(
        &s.store,
        &s.repo,
        None,
        &mut ui,
        &LoginArgs {
            no_verify: true,
            ..args("asked")
        },
        SecretSource::Prompt,
    )
    .await
    .unwrap();
    assert_eq!(ui.questions.len(), 2, "{:?}", ui.questions);
    assert!(ui.questions[0].contains("Client ID"));
    assert!(ui.questions[1].contains("input is hidden"));
    let out = ui.text();
    assert!(out.contains("Pass --region de, sg or ru"), "{out}");
    assert_clean(&out, "1111");
    assert_eq!(s.store.get("asked").unwrap(), credentials("1111"));

    // stdin: весь ввод до EOF, с обрезанными краями.
    let text = format!("{}\r\n", client_secret("2222"));
    let mut input = text.as_bytes();
    login(
        &s.store,
        &s.repo,
        None,
        &mut ScriptedUi::default(),
        &LoginArgs {
            client_id: Some(client_id("2222")),
            secret_stdin: true,
            no_verify: true,
            ..args("stdin")
        },
        SecretSource::Reader(&mut input),
    )
    .await
    .unwrap();
    assert_eq!(s.store.get("stdin").unwrap(), credentials("2222"));

    // Без терминала вопросов нет: нужны флаги.
    for (case, source, expected) in [
        (args("ci"), SecretSource::Prompt, "pass --client-id"),
        (
            LoginArgs {
                client_id: Some(client_id("3333")),
                ..args("ci")
            },
            SecretSource::Prompt,
            "pass --secret-file <PATH> or --secret-stdin",
        ),
    ] {
        let mut ui = ScriptedUi::default();
        let err = login(&s.store, &s.repo, None, &mut ui, &case, source)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{expected}: {err}");
        assert!(ui.questions.is_empty());
    }
    assert!(!s.store.contains("ci").unwrap());
}

/// Ни одна ошибка входа не показывает секрет и ничего не сохраняет.
#[tokio::test]
async fn failures_store_nothing_and_never_show_the_secret() {
    let s = setup();
    let server = token_server(&credentials("9999")).await;
    // HTTP 401 с телом, в котором отражены учётные данные.
    let unauthorized = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(401).set_body_string(format!(
            "invalid client {} / {}",
            client_id("4321"),
            client_secret("4321")
        )))
        .mount(&unauthorized)
        .await;

    let tag = "4321";
    let good = s.secret_file("good.txt", &client_secret(tag));
    // Секрет с пробелом внутри и с кавычкой — не та форма.
    let spaced = s.secret_file("spaced.txt", &format!("{} x", client_secret(tag)));
    let quoted = s.secret_file("quoted.txt", &format!("\"{}\"", client_secret(tag)));
    let empty = s.secret_file("empty.txt", " \n");
    let missing = s.dir.path().join("missing.txt");
    let with_id = |profile: &str| LoginArgs {
        client_id: Some(client_id(tag)),
        ..args(profile)
    };

    let rejected = Verifier::with_base_url(&server.uri());
    let http_401 = Verifier::with_base_url(&unauthorized.uri());
    // Порт 9 (discard) на loopback закрыт: соединение не устанавливается.
    let unreachable = Verifier::with_base_url("http://127.0.0.1:9");

    let cases: Vec<(LoginArgs, &Path, Option<&Verifier>, &str)> = vec![
        (with_id("ci"), &good, Some(&rejected), "code 203817914"),
        (with_id("ci"), &good, Some(&http_401), "HTTP 401"),
        (with_id("ci"), &good, Some(&unreachable), "could not reach"),
        (with_id("ci"), &spaced, None, "not allowed"),
        (with_id("ci"), &quoted, None, "not allowed"),
        (with_id("ci"), &empty, None, "client secret is empty"),
        (with_id("ci"), &missing, None, "cannot open the secret file"),
        (
            LoginArgs {
                client_id: Some(format!("{} 1", client_id(tag))),
                ..args("ci")
            },
            &good,
            None,
            "invalid API client ID",
        ),
        (
            LoginArgs {
                secret_argument: Some(Discarded),
                ..with_id("ci")
            },
            &good,
            None,
            "not accepted as a command-line argument",
        ),
        (
            LoginArgs {
                stray: vec![Discarded],
                ..with_id("ci")
            },
            &good,
            None,
            "takes no positional arguments",
        ),
        (
            LoginArgs {
                default_apps: vec!["com.example.app".into()],
                ..with_id("ci")
            },
            &good,
            None,
            "invalid app ID",
        ),
        (
            LoginArgs {
                default_packages: vec!["not a package".into()],
                ..with_id("ci")
            },
            &good,
            None,
            "invalid package name",
        ),
        (with_id("bad name"), &good, None, "invalid profile name"),
    ];
    for (case, file, verifier, expected) in cases {
        let mut ui = ScriptedUi::default();
        let err = login(
            &s.store,
            &s.repo,
            verifier,
            &mut ui,
            &case,
            SecretSource::File(file),
        )
        .await
        .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains(expected), "{expected}: {text}");
        assert_clean(&text, tag);
        assert_clean(&ui.text(), tag);
        if verifier.is_some() {
            assert!(text.contains("Nothing was stored"), "{text}");
            assert!(text.contains("--no-verify"), "{text}");
        }
    }
    assert!(!s.store.contains("ci").unwrap());
    assert!(!s.repo.path().exists());
}

/// Хранилище, которое отказывает в записи.
struct FailingStore;

impl CredentialStore for FailingStore {
    fn get(&self, profile: &str) -> Result<ApiClientCredentials, StoreError> {
        Err(StoreError::NotFound {
            profile: profile.to_owned(),
        })
    }

    fn set(&self, _: &str, _: &ApiClientCredentials) -> Result<(), StoreError> {
        Err(StoreError::Backend("access denied".into()))
    }

    fn delete(&self, _: &str) -> Result<(), StoreError> {
        Err(StoreError::Unavailable("locked".into()))
    }

    fn check_available(&self) -> Result<(), StoreError> {
        Err(StoreError::Unavailable("locked".into()))
    }

    fn get_oauth(&self, profile: &str) -> Result<OAuthCredentials, StoreError> {
        Err(StoreError::OAuthNotFound {
            profile: profile.to_owned(),
        })
    }

    fn set_oauth(&self, _: &str, _: &OAuthCredentials) -> Result<(), StoreError> {
        Err(StoreError::Backend("access denied".into()))
    }

    fn delete_oauth(&self, _: &str) -> Result<(), StoreError> {
        Err(StoreError::Unavailable("locked".into()))
    }
}

#[tokio::test]
async fn keychain_failures_leave_the_profile_untouched() {
    let s = setup();
    let good = s.secret_file("good.txt", &client_secret("5555"));
    let login_args = LoginArgs {
        client_id: Some(client_id("5555")),
        no_verify: true,
        ..args("locked")
    };
    let err = login(
        &FailingStore,
        &s.repo,
        None,
        &mut ScriptedUi::default(),
        &login_args,
        SecretSource::File(&good),
    )
    .await
    .unwrap_err();
    let text = format!("{err:#}");
    assert!(
        text.contains("cannot save the API client credentials"),
        "{text}"
    );
    assert_clean(&text, "5555");
    assert!(!s.repo.path().exists());

    // Хранилище недоступно: статус показывает это, выход не трогает профиль.
    s.repo.upsert("locked", ProfileSettings::default()).unwrap();
    let mut ui = ScriptedUi::default();
    let err = status(
        &FailingStore,
        &s.repo,
        None,
        None,
        &mut ui,
        &status_args(None, false),
    )
    .await
    .unwrap_err();
    assert!(
        ui.text().contains("Keychain:     not available"),
        "{}",
        ui.text()
    );
    assert!(err.to_string().contains("not ready"), "{err}");
    let err = logout(
        &FailingStore,
        &s.repo,
        None,
        &Verifier::new(),
        &mut ScriptedUi::default(),
        "locked",
        false,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("the profile was kept"),
        "{err:#}"
    );
    assert!(s.repo.get("locked").unwrap().is_some());

    // Файл профилей не записывается — хранилище возвращается к прежнему состоянию.
    let previous = credentials("6666");
    s.store.set("locked", &previous).unwrap();
    let mut permissions = fs::metadata(s.repo.path()).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(s.repo.path(), permissions).unwrap();
    // root (CI в контейнере) пишет и в файл только для чтения: там сбой записи так не
    // воспроизвести, и эта часть проверки пропускается.
    if fs::OpenOptions::new()
        .write(true)
        .open(s.repo.path())
        .is_ok()
    {
        eprintln!("skipped: the read-only profiles file is still writable (running as root)");
        return;
    }
    for profile in ["locked", "fresh"] {
        let err = login(
            &s.store,
            &s.repo,
            None,
            &mut ScriptedUi::default(),
            &LoginArgs {
                client_id: Some(client_id("5555")),
                no_verify: true,
                ..args(profile)
            },
            SecretSource::File(&good),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("keychain was left unchanged"),
            "{err:#}"
        );
    }
    assert_eq!(s.store.get("locked").unwrap(), previous);
    assert!(!s.store.contains("fresh").unwrap());
}

#[tokio::test]
async fn status_of_all_profiles_and_logout_of_a_missing_one() {
    let s = setup();
    s.store.set("ready", &credentials("7777")).unwrap();
    s.repo
        .upsert(
            "ready",
            ProfileSettings {
                region: Region::De,
                allow_destructive: true,
                toolsets: vec!["apps".into(), "reviews".into()],
                ..ProfileSettings::default()
            },
        )
        .unwrap();
    s.repo.upsert("empty", ProfileSettings::default()).unwrap();

    let mut ui = ScriptedUi::default();
    let err = status(
        &s.store,
        &s.repo,
        None,
        None,
        &mut ui,
        &status_args(None, false),
    )
    .await
    .unwrap_err();
    let out = ui.text();
    assert!(out.contains("Profile:      empty"), "{out}");
    assert!(out.contains("Profile:      ready"), "{out}");
    assert!(out.contains("Region:       de (Germany"), "{out}");
    assert!(out.contains("Access:       destructive"), "{out}");
    assert!(out.contains("Toolsets:     apps, reviews"), "{out}");
    assert_clean(&out, "7777");
    let text = err.to_string();
    assert!(text.contains("profile `empty`"), "{text}");
    assert!(!text.contains("profile `ready`"), "{text}");

    // Профиль не из файла показывается с настройками по умолчанию.
    s.store.set("loose", &credentials("8888")).unwrap();
    let mut ui = ScriptedUi::default();
    status(
        &s.store,
        &s.repo,
        None,
        None,
        &mut ui,
        &status_args(Some("loose"), false),
    )
    .await
    .unwrap();
    assert!(ui.text().contains("Settings:     none"), "{}", ui.text());

    // Выход из несуществующего профиля — не ошибка.
    let mut ui = ScriptedUi::default();
    logout(
        &s.store,
        &s.repo,
        None,
        &Verifier::new(),
        &mut ui,
        "nobody",
        false,
    )
    .await
    .unwrap();
    let out = ui.text();
    assert!(out.contains("No API client credentials stored"), "{out}");
    assert!(out.contains("has no saved settings"), "{out}");
    assert!(
        logout(
            &s.store,
            &s.repo,
            None,
            &Verifier::new(),
            &mut ScriptedUi::default(),
            "bad name",
            false
        )
        .await
        .is_err()
    );
    assert!(s.store.contains("ready").unwrap());
}

// ---------- Настройки сервера и одобрение ----------

#[tokio::test]
async fn login_keeps_the_settings_and_the_approval() {
    let s = setup();
    let config = ProfileConfig {
        access: ProfileAccess::new(AccessLevel::Write, vec![s.dir.path().into()]),
        toolsets: vec!["listing".into()],
        dynamic_toolsets: false,
        tools_file: vec![s.dir.path().join("my-tools.toml")],
        limits: Limits {
            timeout: Some(15),
            max_response_bytes: Some(4096),
            log_level: Some("debug".into()),
        },
    };
    let mut settings = ProfileSettings::default();
    settings.set_config(&config);
    s.repo.upsert("work", settings).unwrap();

    let file = s.secret_file("secret.txt", &client_secret("7248"));
    let login_args = LoginArgs {
        client_id: Some(client_id("7248")),
        region: Some(Region::Sg),
        no_verify: true,
        ..args("work")
    };
    login(
        &s.store,
        &s.repo,
        None,
        &mut ScriptedUi::default(),
        &login_args,
        SecretSource::File(&file),
    )
    .await
    .unwrap();
    let saved = s.repo.get("work").unwrap().unwrap();
    assert_eq!(saved.region, Region::Sg);
    assert_eq!(saved.config(), config);
}

#[tokio::test]
async fn logout_removes_the_approval_before_anything_else() {
    for forget in [false, true] {
        let s = setup();
        let app = "100000001";
        let settings = ProfileSettings {
            allow_write: true,
            projects: vec![PROJECT.into()],
            app_secrets: vec![app.into()],
            ..ProfileSettings::default()
        };
        let secret = appgallery_connect_api::AppCredentials::new(app, None, client_secret("app"));
        s.store.set("work", &credentials("7248")).unwrap();
        s.store
            .set_oauth("work", &crate::testing::sign_in("7248"))
            .unwrap();
        s.store
            .set_project("work", PROJECT, &credentials("prj"))
            .unwrap();
        s.store.set_app_secret("work", &secret.unwrap()).unwrap();
        s.repo.upsert("work", settings.clone()).unwrap();
        let access = settings.config().access;
        let mut approvals = Approvals::default();
        approvals.save("work", &access).unwrap();
        approvals.save("other", &access).unwrap();
        let server = MockServer::start().await;
        let verifier = Verifier::with_base_url(&server.uri());

        // Одобрение не удалилось — ничего не удалено и вход не отозван.
        approvals.broken = true;
        let mut ui = ScriptedUi::default();
        let err = logout(
            &s.store,
            &s.repo,
            Some(&approvals),
            &verifier,
            &mut ui,
            "work",
            forget,
        )
        .await
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("nothing was removed"), "{err}");
        assert!(err.contains("locked"), "{err}");
        assert_eq!(ui.text(), "");
        assert!(s.store.contains("work").unwrap());
        assert!(s.store.contains_oauth("work").unwrap());
        assert!(s.store.get_project("work", PROJECT).is_ok());
        assert!(s.store.get_app_secret("work", app).is_ok());
        assert_eq!(s.repo.get("work").unwrap(), Some(settings));
        assert!(server.received_requests().await.unwrap().is_empty());

        // Повтор после сбоя удаляет всё, чужое одобрение остаётся.
        approvals.broken = false;
        Mock::given(method("POST"))
            .and(path("/oauth2/v3/revoke"))
            .respond_with(ResponseTemplate::new(200))
            .expect(u64::from(forget))
            .mount(&server)
            .await;
        logout(
            &s.store,
            &s.repo,
            Some(&approvals),
            &verifier,
            &mut ScriptedUi::default(),
            "work",
            forget,
        )
        .await
        .unwrap();
        assert_eq!(approvals.load("work").unwrap(), None);
        assert!(approvals.load("other").unwrap().is_some());
        assert!(!s.store.contains("work").unwrap());
        assert!(!s.store.contains_oauth("work").unwrap());
        assert!(s.store.get_project("work", PROJECT).is_err());
        assert!(s.store.get_app_secret("work", app).is_err());
        assert_eq!(s.repo.get("work").unwrap(), None);
    }
}

#[tokio::test]
async fn logout_removes_the_approval_of_a_profile_missing_from_the_file() {
    let s = setup();
    let approvals = Approvals::default();
    approvals
        .save("work", &ProfileAccess::new(AccessLevel::Write, vec![]))
        .unwrap();
    let mut ui = ScriptedUi::default();
    logout(
        &s.store,
        &s.repo,
        Some(&approvals),
        &Verifier::new(),
        &mut ui,
        "work",
        false,
    )
    .await
    .unwrap();
    assert!(ui.text().contains("has no saved settings"), "{}", ui.text());
    assert_eq!(approvals.load("work").unwrap(), None);
}

/// `auth status` профиля `work`: текст и ошибка команды.
async fn status_of(s: &Setup, approvals: Option<&Approvals>) -> (String, String) {
    let approvals = approvals.map(|store| store as &dyn ApprovalStore);
    let mut ui = ScriptedUi::default();
    let args = status_args(Some("work"), false);
    let result = status(&s.store, &s.repo, approvals, None, &mut ui, &args).await;
    let error = result.err().map(|err| err.to_string()).unwrap_or_default();
    (ui.text(), error)
}

#[tokio::test]
async fn status_shows_the_settings_in_effect() {
    let s = setup();
    s.store.set("work", &credentials("7248")).unwrap();
    let (out, err) = status_of(&s, None).await;
    assert_eq!(err, "");
    for line in [
        "Settings:     none in profiles.toml",
        "Access:       read",
        "Approval:     not used on this platform",
        "Toolsets:     apps, releases, reviews (default)",
        "Custom tools: 0 defined, 0 registered",
        "tools.toml (not found)",
        "Timeout:      60 s",
        "Log level:    RUST_LOG, otherwise warn",
    ] {
        assert!(out.contains(line), "{line}: {out}");
    }

    // Права действуют в пределах одобренных; файлы инструментов, каталоги и пределы — из
    // профиля.
    let dir = s.dir.path().canonicalize().unwrap();
    let tools_file = dir.join("my-tools.toml");
    fs::write(&tools_file, crate::cli::tools::tests::SAMPLE).unwrap();
    let mut settings = ProfileSettings::default();
    settings.set_config(&ProfileConfig {
        access: ProfileAccess::new(AccessLevel::Destructive, vec![dir.clone()]),
        toolsets: vec!["reviews".into()],
        dynamic_toolsets: true,
        tools_file: vec![tools_file.clone()],
        limits: Limits {
            timeout: Some(15),
            max_response_bytes: Some(4096),
            log_level: Some("info".into()),
        },
    });
    s.repo.upsert("work", settings).unwrap();
    let approvals = Approvals::default();
    approvals
        .save("work", &ProfileAccess::new(AccessLevel::Write, vec![dir]))
        .unwrap();
    let (out, err) = status_of(&s, Some(&approvals)).await;
    assert_eq!(err, "");
    for line in [
        "Access:       write",
        "Approval:     only `write",
        "Warning:      ",
        "Toolsets:     reviews (and others on demand)",
        "Timeout:      15 s",
        "Max response: 4096 bytes",
        "Log level:    info",
        &tools_file.display().to_string(),
    ] {
        assert!(out.contains(line), "{line}: {out}");
    }
    assert_clean(&out, "7248");
}

#[tokio::test]
async fn status_shows_settings_that_stop_the_server() {
    let s = setup();
    s.store.set("work", &credentials("7248")).unwrap();
    let missing = s.dir.path().join("missing.toml");
    let cases = [
        (
            ProfileConfig {
                toolsets: vec!["nope".into()],
                ..ProfileConfig::default()
            },
            "unknown toolset `nope`",
        ),
        (
            ProfileConfig {
                tools_file: vec![missing],
                ..ProfileConfig::default()
            },
            "cannot read the custom tools file",
        ),
    ];
    for (config, expected) in cases {
        let mut settings = ProfileSettings::default();
        settings.set_config(&config);
        s.repo.upsert("work", settings).unwrap();
        let (out, err) = status_of(&s, None).await;
        assert!(out.contains("Tools:        unknown"), "{out}");
        assert!(err.contains(expected), "{err}");
        assert!(err.contains("`appgallery-connect-mcp ui`"), "{err}");
        assert!(!err.contains("auth login"), "{err}");
    }
}

// ---------- API-клиенты проектов ----------

const PROJECT: &str = "736430079245000001";

fn project_args(profile: &str) -> ProjectAddArgs {
    ProjectAddArgs {
        profile: ProfileArg {
            profile: profile.into(),
        },
        project_id: None,
        credential_file: None,
        client_id: None,
        secret_file: None,
        secret_stdin: false,
        no_verify: false,
        secret_argument: None,
        stray: Vec::new(),
    }
}

/// Файл `agc-apiclient-*.json` клиента проекта с учётными данными `tag`.
fn credential_file(s: &Setup, tag: &str, kind: &str, region: &str) -> PathBuf {
    let text = serde_json::json!({
        "type": kind,
        "developer_id": "1000",
        "client_id": client_id(tag),
        "client_secret": client_secret(tag),
        "project_id": PROJECT,
        "configuration_version": "1.0",
        "region": region,
    })
    .to_string();
    s.secret_file(&format!("agc-apiclient-{tag}.json"), &text)
}

/// Профиль `work` в регионе `ru` с клиентом команды `team`.
fn with_team_profile(s: &Setup) {
    s.store.set("work", &credentials("team")).unwrap();
    s.repo
        .upsert(
            "work",
            ProfileSettings {
                region: Region::Ru,
                ..ProfileSettings::default()
            },
        )
        .unwrap();
}

#[tokio::test]
async fn project_add_from_credential_file_stores_after_a_token() {
    let s = setup();
    with_team_profile(&s);
    let expected = credentials("prj1");
    let server = token_server(&expected).await;
    let verifier = Verifier::with_base_url(&server.uri());
    let file = credential_file(&s, "prj1", "project_client_id", "RU");
    let args = ProjectAddArgs {
        credential_file: Some(file.clone()),
        ..project_args("work")
    };
    let mut ui = ScriptedUi::default();
    project_add(
        &s.store,
        &s.repo,
        Some(&verifier),
        &mut ui,
        &args,
        ProjectSource::CredentialFile(&file),
    )
    .await
    .unwrap();
    let out = ui.text();
    assert!(out.contains(&format!("Project: {PROJECT}")), "{out}");
    assert!(out.contains("Client ID: 10***j1"), "{out}");
    assert!(out.contains("issued an access token"), "{out}");
    assert!(
        out.contains(&format!("account `work/project/{PROJECT}`")),
        "{out}"
    );
    assert!(out.contains("credential file is not needed"), "{out}");
    assert_clean(&out, "prj1");
    assert_eq!(s.store.get_project("work", PROJECT).unwrap(), expected);
    // Клиент команды не тронут, проект — в файле профилей, путь к файлу — нигде.
    assert_eq!(s.store.get("work").unwrap(), credentials("team"));
    let saved = s.repo.get("work").unwrap().unwrap();
    assert_eq!(saved.projects, [PROJECT]);
    let profiles = fs::read_to_string(s.repo.path()).unwrap();
    assert!(
        profiles.contains(&format!("projects = [\"{PROJECT}\"]")),
        "{profiles}"
    );
    assert_clean(&profiles, "prj1");
    assert!(!profiles.contains("agc-apiclient"), "{profiles}");
    // Файл можно удалить: клиент работает и без него.
    fs::remove_file(&file).unwrap();
    let (projects, problems) =
        crate::profiles::load_projects(&s.store, "work", &saved.projects).unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(projects[0].credentials(), &expected);

    // Статус показывает проект с маской идентификатора и проверяет его токен (клиента
    // команды метод получения токена здесь не знает, поэтому статус — с ошибкой).
    let mut ui = ScriptedUi::default();
    status(
        &s.store,
        &s.repo,
        None,
        Some(&verifier),
        &mut ui,
        &status_args(Some("work"), true),
    )
    .await
    .unwrap_err();
    let out = ui.text();
    assert!(
        out.contains(&format!("Projects:     {PROJECT}: client 10***j1, stored")),
        "{out}"
    );
    assert!(out.contains("token ok"), "{out}");
    assert_clean(&out, "prj1");

    // Удаление проекта — из хранилища и из профиля; повтор — не ошибка.
    let mut ui = ScriptedUi::default();
    project_remove(&s.store, &s.repo, &mut ui, "work", PROJECT).unwrap();
    assert!(
        ui.text().contains("removed from the system keychain"),
        "{}",
        ui.text()
    );
    assert!(s.store.get_project("work", PROJECT).is_err());
    assert!(s.repo.get("work").unwrap().unwrap().projects.is_empty());
    let mut ui = ScriptedUi::default();
    project_remove(&s.store, &s.repo, &mut ui, "work", PROJECT).unwrap();
    assert!(
        ui.text().contains("No project-level API client"),
        "{}",
        ui.text()
    );
    assert_eq!(s.store.get("work").unwrap(), credentials("team"));
}

/// `auth project add --credential-file`: текст ошибки и вывод.
async fn add_file(
    s: &Setup,
    verifier: &Verifier,
    file: PathBuf,
    project_id: Option<&str>,
) -> (String, String) {
    let args = ProjectAddArgs {
        credential_file: Some(file.clone()),
        project_id: project_id.map(str::to_owned),
        ..project_args("work")
    };
    let mut ui = ScriptedUi::default();
    let result = project_add(
        &s.store,
        &s.repo,
        Some(verifier),
        &mut ui,
        &args,
        ProjectSource::CredentialFile(&file),
    )
    .await;
    (format!("{:#}", result.unwrap_err()), ui.text())
}

#[tokio::test]
async fn project_add_stores_nothing_when_the_token_fails_or_the_file_is_wrong() {
    let s = setup();
    with_team_profile(&s);
    // Метод получения токена знает только другой клиент и отражает секрет в отказе.
    let server = token_server(&credentials("other")).await;
    let verifier = Verifier::with_base_url(&server.uri());
    let (err, out) = add_file(
        &s,
        &verifier,
        credential_file(&s, "bad1", "project_client_id", "RU"),
        None,
    )
    .await;
    assert!(err.contains("Nothing was stored"), "{err}");
    assert!(err.contains("code 203817914"), "{err}");
    assert_clean(&err, "bad1");
    assert_clean(&out, "bad1");

    // Файл клиента команды, другой регион, чужой проект, испорченный файл.
    let (err, _) = add_file(
        &s,
        &verifier,
        credential_file(&s, "bad2", "team_client_id", "RU"),
        None,
    )
    .await;
    assert!(err.contains("team-level API client"), "{err}");
    let (err, _) = add_file(
        &s,
        &verifier,
        credential_file(&s, "bad3", "project_client_id", "DE"),
        None,
    )
    .await;
    assert!(err.contains("data processing location is de"), "{err}");
    let (err, _) = add_file(
        &s,
        &verifier,
        credential_file(&s, "bad4", "project_client_id", "RU"),
        Some("999"),
    )
    .await;
    assert!(err.contains("does not match the project"), "{err}");
    let broken = s.secret_file(
        "agc-apiclient-broken.json",
        &format!(
            "{{\"type\": \"project_client_id\", \"client_secret\": \"{}\"",
            client_secret("bad5")
        ),
    );
    let (err, _) = add_file(&s, &verifier, broken, None).await;
    assert!(err.contains("cannot be used: not a usable"), "{err}");
    assert_clean(&err, "bad5");

    for tag in ["bad1", "bad2", "bad3", "bad4", "bad5"] {
        assert_clean(&format!("{:?}", s.repo.list().unwrap()), tag);
    }
    assert!(matches!(
        s.store.get_project("work", PROJECT),
        Err(StoreError::ProjectNotFound { .. })
    ));
    assert!(s.repo.get("work").unwrap().unwrap().projects.is_empty());
    // Токен запрашивался только для первого файла: остальные отклонены до запроса.
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn project_add_with_client_id_and_secret_and_logout() {
    let s = setup();
    let expected = credentials("prj2");
    let server = token_server(&expected).await;
    let verifier = Verifier::with_base_url(&server.uri());
    let secret_file = s.secret_file(
        "project-secret.txt",
        &format!("{}\n", client_secret("prj2")),
    );
    let args = ProjectAddArgs {
        project_id: Some(format!(" {PROJECT} ")),
        client_id: Some(client_id("prj2")),
        secret_file: Some(secret_file.clone()),
        ..project_args("work")
    };
    // Профиля ещё нет: сначала `auth login`.
    let source = || ProjectSource::Secret(SecretSource::File(&secret_file));
    let err = project_add(
        &s.store,
        &s.repo,
        Some(&verifier),
        &mut ScriptedUi::default(),
        &args,
        source(),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("auth login --profile work"),
        "{err}"
    );
    assert!(s.store.get_project("work", PROJECT).is_err());

    with_team_profile(&s);
    let mut ui = ScriptedUi::default();
    project_add(&s.store, &s.repo, Some(&verifier), &mut ui, &args, source())
        .await
        .unwrap();
    assert_clean(&ui.text(), "prj2");
    assert_eq!(s.store.get_project("work", PROJECT).unwrap(), expected);
    // Без --project-id и без файла — ошибка до вопросов.
    let err = project_add(
        &s.store,
        &s.repo,
        None,
        &mut ScriptedUi::default(),
        &ProjectAddArgs {
            client_id: Some(client_id("prj2")),
            ..project_args("work")
        },
        ProjectSource::Secret(SecretSource::Prompt),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("--credential-file"), "{err}");
    // Секрет аргументом не принимается.
    let err = project_add(
        &s.store,
        &s.repo,
        None,
        &mut ScriptedUi::default(),
        &ProjectAddArgs {
            secret_argument: Some(Discarded),
            ..project_args("work")
        },
        ProjectSource::Secret(SecretSource::Prompt),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("not accepted"), "{err}");

    // Статус без записи проекта — не готов, с командой `auth project add`.
    s.store.delete_project("work", PROJECT).unwrap();
    let err = status(
        &s.store,
        &s.repo,
        None,
        None,
        &mut ScriptedUi::default(),
        &status_args(Some("work"), false),
    )
    .await
    .unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains(&format!(
            "auth project add --profile work --project-id {PROJECT}"
        )),
        "{text}"
    );
    assert!(!text.contains("auth login"), "{text}");

    // Выход удаляет и клиентов проектов.
    s.store.set_project("work", PROJECT, &expected).unwrap();
    let mut ui = ScriptedUi::default();
    logout(
        &s.store,
        &s.repo,
        None,
        &Verifier::new(),
        &mut ui,
        "work",
        false,
    )
    .await
    .unwrap();
    assert!(s.store.get_project("work", PROJECT).is_err());
    assert!(!s.store.contains("work").unwrap());
    assert!(
        ui.text().contains(&format!("project `{PROJECT}` removed")),
        "{}",
        ui.text()
    );
}
