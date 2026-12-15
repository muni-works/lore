# lore: one data-free binary; data lives in a volume at /data.
#   docker build -t lore .
#   docker buildx build --platform linux/amd64,linux/arm64 -t lore .
# The builder runs on the build host's arch and cross-compiles for the target,
# so arm64 images don't need QEMU-emulated rustc.

FROM --platform=$BUILDPLATFORM rust:1-bookworm AS build
ARG TARGETARCH
# CARGO_BUILD_JOBS caps parallelism on shared hosts (`--build-arg JOBS=4`).
ARG JOBS=0
RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) T=x86_64-unknown-linux-gnu;  DA=amd64; CC_PKG=gcc-x86-64-linux-gnu ;; \
      arm64) T=aarch64-unknown-linux-gnu; DA=arm64; CC_PKG=gcc-aarch64-linux-gnu ;; \
      *) echo "unsupported arch $TARGETARCH"; exit 1 ;; \
    esac; \
    dpkg --add-architecture $DA; apt-get update; \
    apt-get install -y --no-install-recommends $CC_PKG libc6-dev-$DA-cross libssl-dev:$DA pkg-config; \
    rm -rf /var/lib/apt/lists/*; \
    rustup target add $T; echo $T > /target
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY constitution.md ./
COPY docs/llms.txt docs/llms.txt
RUN set -eux; T=$(cat /target); \
    case "$T" in \
      aarch64*) export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
                       PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig ;; \
      x86_64*)  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
                       PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH=/usr/lib/x86_64-linux-gnu/pkgconfig ;; \
    esac; \
    [ "$JOBS" = 0 ] || export CARGO_BUILD_JOBS=$JOBS; \
    nice -n 10 cargo build --release --locked --target $T -p lore-cli; \
    cp target/$T/release/lore /lore

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends libssl3 ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /lore /usr/local/bin/lore
ENV LORE_DATA_DIR=/data \
    LORE_PORT=8080 \
    RUST_LOG=info
VOLUME /data
WORKDIR /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=60s \
  CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1
ENTRYPOINT ["lore", "--foreground"]
CMD ["serve"]
