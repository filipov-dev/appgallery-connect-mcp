//! Сопоставление конкретного пути запроса `api_request` с шаблонами операций спецификации.
//!
//! Уровень доступа произвольного запроса определяется по операции, которой он
//! соответствует (в том числе по исключённым операциям). Сопоставление намеренно широкое,
//! чтобы запрос нельзя было провести по более низкому уровню, записав путь иначе:
//!
//! - сегменты пути сравниваются после percent-декодирования, до трёх раундов (`app%2Dinfo`
//!   и `app%252Dinfo` — это `app-info`): если что-то между нами и API раскодирует путь
//!   повторно, он всё равно совпадёт со своей операцией;
//! - литералы сравниваются без учёта регистра (`/api/publish/v2/APP-SUBMIT`);
//! - параметр шаблона (`{appId}`, в том числе внутри сегмента) совпадает с любым непустым
//!   текстом;
//! - завершающий `/` не учитывается;
//! - версия API сравнивается точно: `/api/publish/v2/…` и `/api/publish/v3/…` — разные пути.
//!
//! Если запросу соответствует несколько операций, берутся самые точные (с наибольшей
//! литеральной частью шаблона) и из них наибольший уровень доступа. Совпадений нет —
//! уровень по методу: `GET` — чтение, `DELETE` — удаление, остальные — запись.
//!
//! Операции с `callable = false` закрыты для `api_request` при любом методе
//! ([`blocked_operation`]): шаги загрузки Upload Management API выдают одноразовые адреса и
//! коды загрузки, получение токена — учётные данные. Если в каталоге такой операции (путь
//! без последнего сегмента) нет ни одной вызываемой операции, закрыт весь каталог: так
//! соседние и старые пути того же назначения (`/api/publish/v2/upload-url` старой версии
//! Upload Management API) тоже не вызываются.
//!
//! Кроме того, путь сравнивается в том виде, к которому его может привести сервер API на
//! Java ([`normalized_segments`]: раскодированные `/` и `\`, отрезанные параметры сегмента
//! после `;`, пробелы, завершающие точки, суффиксы сегментов вроде `.json`). Совпадение в
//! таком виде повышает уровень запроса и закрывает путь так же, как точное
//! ([`blocked_operation`]), а путь, который совпал с операцией только так, или неизвестный
//! путь с подозрительными сегментами ([`suspicious_segment`]) отклоняется: уровень такого
//! запроса проверить нельзя. Раскодированный `;` отклоняется в любом пути.

use appgallery_connect_api::path::{decoded_variants, normalized_segments};
use appgallery_connect_api::spec::{
    AccessLevel, ExcludedOperationDef, HttpMethod, OperationDef, excluded_operations, operations,
};

/// Операция спецификации, которой соответствует запрос.
#[derive(Debug, Clone, Copy)]
pub enum RouteMatch {
    Operation(&'static OperationDef),
    Excluded(&'static ExcludedOperationDef),
}

impl RouteMatch {
    pub fn access(&self) -> AccessLevel {
        match self {
            Self::Operation(op) => op.access,
            Self::Excluded(op) => op.access,
        }
    }

    pub fn path(&self) -> &'static str {
        match self {
            Self::Operation(op) => op.path,
            Self::Excluded(op) => op.path,
        }
    }

    /// Длина литеральной части шаблона (без параметров): чем больше, тем точнее
    /// совпадение.
    fn literal_len(&self) -> usize {
        let mut len = 0;
        let mut depth = 0usize;
        for c in self.path().chars() {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ if depth == 0 => len += 1,
                _ => {}
            }
        }
        len
    }
}

/// Уровень доступа запроса и самая точная операция, которой он соответствует.
#[derive(Debug, Clone, Copy)]
pub struct Route {
    pub access: AccessLevel,
    /// Самое точное совпадение (сначала операции с инструментом); `None` — путь неизвестен.
    pub matched: Option<RouteMatch>,
}

/// Все операции (и исключённые), которым соответствует запрос `method path` (в любом
/// раунде percent-декодирования), от самых точных. `path` — относительный путь без query.
pub fn match_route(method: HttpMethod, path: &str) -> Vec<RouteMatch> {
    match_views(method, &decoded_views(path))
}

/// Уровень доступа запроса (см. описание модуля). `Err` — текст для агента: путь
/// отклоняется, потому что API может привести его к другой операции.
pub fn route(method: HttpMethod, path: &str) -> Result<Route, String> {
    if let Some(segment) = raw_segments(path)
        .into_iter()
        .find(|segment| decoded_variants(segment).iter().any(|v| v.contains(';')))
    {
        return Err(format!(
            "`{} {path}`: the path segment `{segment}` contains an encoded `;`. The API may cut \
             a path segment at `;`, so the access level of this request cannot be checked; \
             remove it from the path",
            method.as_str()
        ));
    }
    let found = precise(match_route(method, path));
    let normalized = precise(match_views(method, &normalized_views(path)));
    if found.is_empty() {
        if let Some(op) = normalized.first() {
            return Err(format!(
                "`{} {path}` does not match any operation as written, but the API may read it \
                 as `{} {}` (after decoding, cutting `;…`, spaces, trailing dots or a suffix \
                 like `.json`). Write the path of the operation exactly",
                method.as_str(),
                method.as_str(),
                op.path()
            ));
        }
        if let Some(segment) = raw_segments(path)
            .into_iter()
            .find(|segment| suspicious_segment(segment))
        {
            return Err(format!(
                "`{} {path}` does not match any known operation, and its segment `{segment}` \
                 has an encoded `/`, `\\`, `%`, `;` or whitespace or ends with `.` or a space: \
                 the API may read such a path as another operation, so its access level cannot \
                 be checked. Write the path without these characters; `api_search` finds the \
                 operation you need",
                method.as_str()
            ));
        }
    }
    let access = found
        .iter()
        .chain(&normalized)
        .map(RouteMatch::access)
        .max()
        .unwrap_or_else(|| access_by_method(method));
    let matched = found
        .iter()
        .find(|m| matches!(m, RouteMatch::Operation(_)))
        .or(found.first())
        .copied();
    Ok(Route { access, matched })
}

/// Самые точные совпадения: с наибольшей литеральной частью шаблона.
fn precise(found: Vec<RouteMatch>) -> Vec<RouteMatch> {
    let best = found.first().map_or(0, RouteMatch::literal_len);
    found
        .into_iter()
        .filter(|m| m.literal_len() == best)
        .collect()
}

/// Сегмент неизвестного пути, который API может прочитать иначе, чем мы: в раскодированном
/// виде есть `/`, `\`, `%` (двойное кодирование), `;` или пробельный символ, или сегмент
/// кончается на `.` или пробел.
pub fn suspicious_segment(segment: &str) -> bool {
    let variants = decoded_variants(segment);
    variants.iter().skip(1).any(|value| {
        value.contains(['/', '\\', '%', ';']) || value.chars().any(char::is_whitespace)
    }) || variants
        .iter()
        .any(|value| value.ends_with('.') || value.ends_with(char::is_whitespace))
}

fn match_views(method: HttpMethod, views: &[Vec<String>]) -> Vec<RouteMatch> {
    let mut found = Vec::new();
    for op in operations() {
        if op.method == method && views.iter().any(|view| matches(op.path, view)) {
            found.push(RouteMatch::Operation(op));
        }
    }
    for op in excluded_operations() {
        if op.method == method && views.iter().any(|view| matches(op.path, view)) {
            found.push(RouteMatch::Excluded(op));
        }
    }
    found.sort_by_key(|m| std::cmp::Reverse(m.literal_len()));
    found
}

/// Уровень доступа по методу, когда путь не совпал ни с одной операцией.
pub fn access_by_method(method: HttpMethod) -> AccessLevel {
    match method {
        HttpMethod::Get => AccessLevel::Read,
        HttpMethod::Delete => AccessLevel::Destructive,
        HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch => AccessLevel::Write,
    }
}

/// Операция с `callable = false`, к которой относится путь при любом методе: путь совпадает
/// с её шаблоном или лежит в её закрытом каталоге (см. описание модуля). Путь проверяется
/// во всех раундах percent-декодирования и в том виде, к которому его может привести сервер
/// API (`/api/publish/v2/upload-url%3B/for-obs`, `/api/oauth2%20/v1/token`).
pub fn blocked_operation(path: &str) -> Option<&'static ExcludedOperationDef> {
    let mut views = decoded_views(path);
    views.extend(normalized_views(path));
    excluded_operations()
        .iter()
        .filter(|op| !op.callable)
        .find(|op| {
            let dir = closed_directory(op.path);
            views.iter().any(|segments| {
                matches(op.path, segments)
                    || dir.as_ref().is_some_and(|dir| starts_with(dir, segments))
            })
        })
}

/// Каталог операции `template` (шаблон без последнего сегмента), если он закрыт целиком:
/// в нём нет вызываемых операций, и это не корень группы API (не короче `/api/x/y`).
fn closed_directory(template: &'static str) -> Option<Vec<&'static str>> {
    let mut parts = template_parts(template);
    parts.pop()?;
    if parts.len() < 3 {
        return None;
    }
    let callable = operations().iter().map(|op| op.path).chain(
        excluded_operations()
            .iter()
            .filter(|op| op.callable)
            .map(|op| op.path),
    );
    for path in callable {
        let other = template_parts(path);
        let inside = other.len() >= parts.len()
            && parts
                .iter()
                .zip(&other)
                .all(|(a, b)| a.eq_ignore_ascii_case(b));
        if inside {
            return None;
        }
    }
    Some(parts)
}

fn template_parts(template: &str) -> Vec<&str> {
    let trimmed = template.trim_start_matches('/');
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    trimmed.split('/').collect()
}

/// Сегменты пути как есть, без `/` в начале и пустого последнего.
fn raw_segments(path: &str) -> Vec<&str> {
    let trimmed = path.trim_start_matches('/');
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    trimmed.split('/').collect()
}

/// Варианты пути по раундам percent-декодирования (сегмент, который раскодировался быстрее,
/// остаётся в последнем виде), в нижнем регистре.
fn decoded_views(path: &str) -> Vec<Vec<String>> {
    let segments: Vec<Vec<String>> = raw_segments(path)
        .into_iter()
        .map(decoded_variants)
        .collect();
    let rounds = segments.iter().map(Vec::len).max().unwrap_or(1);
    let mut views: Vec<Vec<String>> = Vec::with_capacity(rounds);
    for round in 0..rounds {
        let view: Vec<String> = segments
            .iter()
            .map(|variants| {
                variants
                    .get(round)
                    .or(variants.last())
                    .map(|value| value.to_lowercase())
                    .unwrap_or_default()
            })
            .collect();
        if !views.contains(&view) {
            views.push(view);
        }
    }
    views
}

/// Путь в виде, к которому его может привести сервер API, и тот же путь без суффиксов
/// сегментов (`batchActive.json`: сопоставление по суффиксу в старых Spring).
fn normalized_views(path: &str) -> Vec<Vec<String>> {
    let view = normalized_segments(path);
    let stripped: Vec<String> = view
        .iter()
        .map(|segment| match segment.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem.trim_end_matches('.').to_string(),
            _ => segment.clone(),
        })
        .collect();
    if stripped == view {
        vec![view]
    } else {
        vec![view, stripped]
    }
}

/// Раскрывает `%XX`; неполные тройки остаются как есть, байты не из UTF-8 заменяются.
/// Нужна для query в `path` после `?`; сегменты пути раскодирует `decoded_variants`.
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn matches(template: &str, segments: &[String]) -> bool {
    let parts = template_parts(template);
    parts.len() == segments.len()
        && parts
            .iter()
            .zip(segments)
            .all(|(part, segment)| match_part(part, segment))
}

/// Начинаются ли сегменты пути с литеральных частей каталога.
fn starts_with(dir: &[&str], segments: &[String]) -> bool {
    segments.len() >= dir.len()
        && dir
            .iter()
            .zip(segments)
            .all(|(part, segment)| match_part(part, segment))
}

/// Один сегмент шаблона: литерал или `префикс{параметр}суффикс` (параметр непустой).
fn match_part(part: &str, segment: &str) -> bool {
    let (Some(open), Some(close)) = (part.find('{'), part.rfind('}')) else {
        return part.eq_ignore_ascii_case(segment);
    };
    let prefix = &part[..open];
    let suffix = part.get(close + 1..).unwrap_or_default();
    segment.len() > prefix.len() + suffix.len()
        && segment
            .get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
        && segment
            .get(segment.len() - suffix.len()..)
            .is_some_and(|s| s.eq_ignore_ascii_case(suffix))
}

#[cfg(test)]
mod tests {
    use appgallery_connect_api::spec::find;

    use super::*;

    /// Уровень и совпадение пути, который должен проходить проверку.
    fn route(method: HttpMethod, path: &str) -> Route {
        super::route(method, path).unwrap_or_else(|err| panic!("{path}: {err}"))
    }

    fn tool(route: &Route) -> Option<&'static str> {
        match route.matched {
            Some(RouteMatch::Operation(op)) => Some(op.tool_name),
            _ => None,
        }
    }

    #[test]
    fn matches_operations_with_path_parameters() {
        let found = route(HttpMethod::Get, "/api/reviews/v1/manage/dev/reviews");
        assert_eq!(found.access, AccessLevel::Read);
        assert_eq!(tool(&found), Some("list_reviews"));

        let found = route(HttpMethod::Get, "/api/reviews/v1/manage/dev/reviews/r-1");
        assert_eq!(tool(&found), Some("get_review"));

        let reply = route(HttpMethod::Post, "/api/reviews/v1/manage/dev/reviews");
        assert_eq!(tool(&reply), Some("reply_review"));
        assert_eq!(reply.access, AccessLevel::Destructive);

        let report = route(
            HttpMethod::Get,
            "/api/report/distribution-operation-quality/v1/IAPExport/100000001",
        );
        assert_eq!(tool(&report), Some("get_iap_report_url"));

        // Параметр пути не бывает пустым.
        assert!(
            route(HttpMethod::Get, "/api/project-service/v1/projects/")
                .matched
                .is_some_and(|m| m.path() == "/api/project-service/v1/projects")
        );
    }

    #[test]
    fn spelling_does_not_lower_the_access_level() {
        for path in [
            "/api/publish/v2/app-submit",
            "/api/publish/v2/APP-SUBMIT",
            "/api/publish/v2/app-submit/",
            "/api/publish/v2/app%2Dsubmit",
            "/api/%70ublish/v2/app-submit",
        ] {
            let found = route(HttpMethod::Post, path);
            assert_eq!(found.access, AccessLevel::Destructive, "{path}");
            assert_eq!(tool(&found), Some("submit_app"), "{path}");
        }
        // POST, который только читает, — чтение; PUT того же каталога — удаление.
        assert_eq!(
            route(
                HttpMethod::Post,
                "/api/pms/product-price-service/v1/manage/product/list"
            )
            .access,
            AccessLevel::Read
        );
        assert_eq!(
            route(
                HttpMethod::Put,
                "/api/pms/product-price-service/v1/manage/product"
            )
            .access,
            AccessLevel::Destructive
        );
        // Удаление POST-запросом — по таблице, а не по методу.
        assert_eq!(
            route(HttpMethod::Post, "/api/publish/v2/cert/delete").access,
            AccessLevel::Destructive
        );
    }

    #[test]
    fn unknown_paths_use_the_method() {
        let path = "/api/publish/v2/something-new";
        for (method, access) in [
            (HttpMethod::Get, AccessLevel::Read),
            (HttpMethod::Post, AccessLevel::Write),
            (HttpMethod::Put, AccessLevel::Write),
            (HttpMethod::Patch, AccessLevel::Write),
            (HttpMethod::Delete, AccessLevel::Destructive),
        ] {
            let found = route(method, path);
            assert_eq!(found.access, access, "{method:?}");
            assert!(found.matched.is_none());
        }
        // Известный путь с другим методом — тоже по методу.
        let found = route(HttpMethod::Delete, "/api/publish/v2/app-info");
        assert!(found.matched.is_none());
        assert_eq!(found.access, AccessLevel::Destructive);
        // Версия сравнивается точно.
        assert!(
            route(HttpMethod::Get, "/api/publish/v3/app-info")
                .matched
                .is_none()
        );
    }

    #[test]
    fn every_operation_matches_itself_and_is_not_blocked() {
        for op in operations() {
            let concrete = op.path.replace('{', "x").replace('}', "");
            let found = route(op.method, &concrete);
            assert!(found.access >= op.access, "{}", op.tool_name);
            assert!(found.matched.is_some(), "{} {concrete}", op.tool_name);
            assert!(blocked_operation(&concrete).is_none(), "{}", op.tool_name);
        }
        for op in excluded_operations().iter().filter(|op| op.callable) {
            assert!(blocked_operation(op.path).is_none(), "{}", op.operation_id);
        }
        assert!(find("list_reviews").is_some());
    }

    #[test]
    fn non_callable_operations_are_blocked_for_any_method() {
        for path in [
            "/api/oauth2/v1/token",
            "/api/publish/v2/upload-url/for-obs",
            "/API/publish/v2/Upload-URL/for-obs/",
            "/api/publish/v2/upload/multipart/init",
            "/api/publish/v2/upload/multipart/parts",
            "/api/publish/v2/upload/multipart/compose",
            // Соседние и старые пути закрытых каталогов.
            "/api/publish/v2/upload-url",
            "/api/publish/v2/upload/multipart/abort",
            "/api/oauth2/v1/other",
        ] {
            let op = blocked_operation(path).unwrap_or_else(|| panic!("{path}"));
            assert!(!op.callable, "{path}");
        }
        for path in [
            "/api/publish/v2/app-info",
            "/api/publish/v2/upload",
            "/api/publish/v2/package-list",
        ] {
            assert!(blocked_operation(path).is_none(), "{path}");
        }
        // Каталог с вызываемыми операциями целиком не закрывается.
        assert!(closed_directory("/api/publish/v2/app-submit").is_none());
    }

    #[test]
    fn decodes_percent_triplets() {
        assert_eq!(percent_decode("a%2Db%2fc"), "a-b/c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%D0%BF"), "п");
    }

    #[test]
    fn multiple_decoding_does_not_lower_the_access_level() {
        for path in [
            "/api/publish/v2/app%252Dsubmit",
            "/api/publish/v2/app%25252Dsubmit",
            "/api/%2570ublish/v2/app-submit",
        ] {
            let found = route(HttpMethod::Post, path);
            assert_eq!(found.access, AccessLevel::Destructive, "{path}");
            assert_eq!(tool(&found), Some("submit_app"), "{path}");
        }
        assert_eq!(
            route(
                HttpMethod::Put,
                "/api/pm%2573/product-price-service/v1/manage/product/batchActive"
            )
            .access,
            route(
                HttpMethod::Put,
                "/api/pms/product-price-service/v1/manage/product/batchActive"
            )
            .access
        );
    }

    #[test]
    fn normalized_paths_do_not_lower_the_access_level() {
        let active = "/api/pms/product-price-service/v1/manage/product/batchActive";
        assert_eq!(
            route(HttpMethod::Put, active).access,
            AccessLevel::Destructive
        );
        // Путь, который API на Java приведёт к операции удаления, отклоняется: так его
        // уровень не проверить.
        for path in [
            "/api/pms%3B/product-price-service/v1/manage/product/batchActive",
            "/api/pms%253Bx=1/product-price-service/v1/manage/product/batchActive",
            "/api/pms%20/product-price-service/v1/manage/product/batchActive",
            "/api/pms./product-price-service/v1/manage/product/batchActive",
            "/api/pms/product-price-service/v1/manage/product/batchActive.json",
            "/api/pms/product-price-service/v1/manage/product%2FbatchActive",
            "/api/publish/v2/app-submit%20",
        ] {
            let method = if path.contains("app-submit") {
                HttpMethod::Post
            } else {
                HttpMethod::Put
            };
            let result = super::route(method, path);
            assert!(result.is_err(), "{path}: {result:?}");
        }
        // Раскодированный `;` отклоняется и в пути, совпавшем с операцией.
        assert!(super::route(HttpMethod::Get, "/api/reviews/v1/manage/dev/reviews/r%3B1").is_err());
        // Неизвестный путь с подозрительным сегментом.
        for path in [
            "/api/publish/v2/something-new%20",
            "/api/publish/v2/something-new.",
            "/api/publish/v2/something%2Fnew",
            "/api/publish/v2/something%255Cnew",
            "/api/publish/v2/something%2520new",
            "/api/publish/v2/some%09thing",
        ] {
            let result = super::route(HttpMethod::Post, path);
            assert!(result.is_err(), "{path}: {result:?}");
        }
        // Обычные пути и значения параметров с такими символами не ломаются.
        assert_eq!(
            route(HttpMethod::Get, "/api/reviews/v1/manage/dev/reviews/r%201").access,
            AccessLevel::Read
        );
        assert_eq!(
            route(HttpMethod::Post, "/api/publish/v2/something.new").access,
            AccessLevel::Write
        );
    }

    #[test]
    fn blocked_operations_are_checked_after_normalization() {
        for path in [
            "/api/publish/v2/upload-url%3B/for-obs",
            "/api/publish/v2/upload-url%253Bx/for-obs",
            "/api/publish/v2/upload-url%20/for-obs",
            "/api/publish/v2/upload-url./for-obs",
            "/api/publish/v2/upload-url%2Ffor-obs",
            "/api/publish/v2/upload-ur%256C/for-obs",
            "/api/publish/v2/upload-url/for-obs.json",
            "/api/oauth2%3B/v1/token",
            "/api/oauth2%20/v1/token",
            "/api/OAUTH2%2509/v1/token",
        ] {
            assert!(blocked_operation(path).is_some(), "{path}");
        }
    }
}
