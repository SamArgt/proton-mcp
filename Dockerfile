FROM rust:1.97.1-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97 AS build
ARG TARGETPLATFORM
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
# Keep dependencies across source edits; isolate native and CI architectures.
# Refresh crate roots so restored source timestamps cannot reuse a stale binary.
# Export the executable in this RUN: cache mounts are absent in later layers.
RUN --mount=type=cache,id=proton-mcp-cargo-${TARGETPLATFORM},target=/var/cache/cargo,sharing=locked \
    --mount=type=cache,id=proton-mcp-target-${TARGETPLATFORM},target=/build/target,sharing=locked \
    touch src/lib.rs src/main.rs \
    && CARGO_HOME=/var/cache/cargo cargo build --release --locked \
    && install -D target/release/proton-mcp /out/proton-mcp

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates poppler-utils \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 proton-mcp \
    && useradd --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin proton-mcp \
    && install -d -o 10001 -g 10001 -m 700 /etc/proton-mcp \
    && install -d -o 10001 -g 10001 -m 700 /run/dashboard-token /run/tunnel-generated \
    && install -d -o 10001 -g 10001 -m 700 /var/lib/proton-mcp/index /var/lib/proton-mcp/sends /run/index-status \
    && touch /etc/proton-mcp/.volume /run/dashboard-token/.volume /run/tunnel-generated/.volume /var/lib/proton-mcp/sends/.volume /var/lib/proton-mcp/index/.volume /run/index-status/.volume
COPY --from=build /out/proton-mcp /usr/local/bin/proton-mcp
USER 10001:10001
ENTRYPOINT ["proton-mcp"]
