FROM rust:1.94.0-bookworm@sha256:365468470075493dc4583f47387001854321c5a8583ea9604b297e67f01c5a4f AS build

ENV CARGO_TARGET_DIR=/cache/target
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,id=deliveryboy-cargo-registry-aarch64-unknown-linux-gnu,target=/usr/local/cargo/registry \
    --mount=type=cache,id=deliveryboy-target-aarch64-unknown-linux-gnu,target=/cache/target \
    cargo build --release --locked && \
    cp "$CARGO_TARGET_DIR/release/deliver" /deliver

FROM scratch
COPY --from=build /deliver /deliver
