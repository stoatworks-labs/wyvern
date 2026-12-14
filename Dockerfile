# Wyvern, headless: the server and its browser UI, with no tray.
#
#   docker build -t wyvern .
#   docker compose up -d          (see compose.yaml)
#
# The UI asks for a password whenever it is reachable from the network; give it one
# with WYVERN_PASSWORD or, better, WYVERN_PASSWORD_FILE pointing at a secret.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release --locked --no-default-features -p wyvern \
 && strip target/release/wyvern

FROM debian:bookworm-slim
# ffmpeg and ffprobe read and check every recording; rclone reaches the cloud
# services. LibreOffice converts decks to PDF and is large, so it is left out unless
# asked for: --build-arg LIBREOFFICE=1.
ARG LIBREOFFICE=0
RUN apt-get update \
 && apt-get install -y --no-install-recommends ffmpeg rclone curl ca-certificates tzdata fonts-dejavu-core \
 && if [ "$LIBREOFFICE" = "1" ]; then apt-get install -y --no-install-recommends libreoffice-impress; fi \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/wyvern /usr/local/bin/wyvern
RUN useradd --uid 1000 --create-home --home-dir /home/wyvern wyvern \
 && mkdir -p /data /media /config/rclone \
 && chown wyvern:wyvern /data /config/rclone
USER wyvern
ENV WYVERN_HEADLESS=1 \
    WYVERN_BIND=0.0.0.0:47600 \
    WYVERN_DATA_DIR=/data \
    WYVERN_MEDIA_ROOTS=/media \
    RCLONE_CONFIG=/config/rclone/rclone.conf
VOLUME ["/data"]
EXPOSE 47600
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["wyvern", "health"]
ENTRYPOINT ["wyvern"]
