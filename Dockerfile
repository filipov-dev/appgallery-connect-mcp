# appgallery-connect-mcp в HTTP-режиме (serve --http-config).
#
#   docker build -t appgallery-connect-mcp .
#   docker run --rm -p 127.0.0.1:8769:8769 \
#     -v "$PWD/http.toml:/etc/appgallery-connect-mcp/http.toml:ro" \
#     -v "$PWD/secrets/agc-client-secret:/run/secrets/agc-client-secret:ro" \
#     appgallery-connect-mcp
#
# Все настройки — в http.toml (пример — http.example.toml): его должен читать пользователь
# контейнера (uid 10001). Файла по умолчанию в образе нет: без токенов доступа клиентов,
# API-клиента и его региона сервер не запускается. В http.toml — только SHA-256 этих
# токенов, клиенты MCP присылают сами токены в заголовке Authorization.
#
# Секрет API-клиента в образ не попадает: он монтируется файлом секрета
# (/run/secrets/agc-client-secret) с правами 0600 или 0400, владелец — пользователь
# контейнера. В файле — только секрет (идентификатор клиента — в поле client_id) или JSON
# {"client_id": "...", "client_secret": "..."} без поля client_id. Подробности —
# docs/http.md.
#
# Бинарник собирается в Alpine статически (musl, без libdbus и OpenSSL), как бинарники
# релизов. Итоговый образ — минимальный alpine: из пакетов только корневые сертификаты
# для rustls, а busybox wget нужен HEALTHCHECK.

ARG RUST_VERSION=1.99.1
ARG ALPINE_VERSION=3.22

FROM docker.io/library/rust:${RUST_VERSION}-alpine${ALPINE_VERSION} AS build

# musl-dev — libc; perl, make и cmake — сборка aws-lc-sys (криптография rustls).
RUN apk add --no-cache musl-dev perl make cmake

WORKDIR /src
# rust-toolchain.toml не копируется: тулчейн задаёт образ (RUST_VERSION).
# Снимок спецификации (crates/appgallery-connect-api/spec/) входит в crates: его
# читает build.rs.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# Цель musl по умолчанию линкуется статически (crt-static). Без символов бинарник
# заметно меньше.
ENV CARGO_PROFILE_RELEASE_STRIP=symbols \
    CARGO_TERM_COLOR=never
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p appgallery-connect-mcp \
    && cp target/release/appgallery-connect-mcp /usr/local/bin/appgallery-connect-mcp
# Статическая сборка: у бинарника нет интерпретатора (PT_INTERP), ldd musl на нём
# завершается ошибкой. Динамический бинарник здесь — регрессия, сборка падает.
RUN if ldd /usr/local/bin/appgallery-connect-mcp >/dev/null 2>&1; then \
        echo "appgallery-connect-mcp is dynamically linked" >&2; exit 1; \
    fi

FROM docker.io/library/alpine:${ALPINE_VERSION}

# ca-certificates — rustls проверяет сертификаты AppGallery Connect API по системным
# корневым сертификатам. Других библиотек статическому бинарнику не нужно.
RUN apk add --no-cache ca-certificates \
    && adduser -D -H -u 10001 -s /sbin/nologin agc \
    && mkdir -p /etc/appgallery-connect-mcp

COPY --from=build /usr/local/bin/appgallery-connect-mcp /usr/local/bin/appgallery-connect-mcp
RUN /usr/local/bin/appgallery-connect-mcp --version

# Непривилегированный пользователь; без allow_path сервер файлов не пишет, образ можно
# запускать read-only. Каталога профилей в образе нет: учётные данные — только из файла
# секрета, регион — из поля region.
USER 10001:10001
EXPOSE 8769

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD wget -q -O /dev/null http://127.0.0.1:8769/health || exit 1

ENTRYPOINT ["/usr/local/bin/appgallery-connect-mcp"]
# Внутри контейнера сервер должен слушать все интерфейсы (listen = "0.0.0.0:8769" в
# http.toml); на хосте публикуйте порт только на loopback (-p 127.0.0.1:8769:8769) или за
# TLS reverse proxy.
CMD ["serve", "--http-config", "/etc/appgallery-connect-mcp/http.toml"]
