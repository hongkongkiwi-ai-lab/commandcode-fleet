FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY packages/proxy/Cargo.toml packages/proxy/Cargo.lock packages/proxy/
COPY packages/proxy/src packages/proxy/src
RUN cargo build --release --manifest-path packages/proxy/Cargo.toml --locked

FROM debian:bookworm-slim
RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates \
  && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/packages/proxy/target/release/commandcode-fleet /usr/local/bin/commandcode-fleet
ENV COMMANDCODE_FLEET_PROXY_HOST=0.0.0.0
EXPOSE 8787 8788
ENTRYPOINT ["commandcode-fleet"]
