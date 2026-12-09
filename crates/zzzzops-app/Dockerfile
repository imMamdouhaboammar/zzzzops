FROM rust:slim AS builder

WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY templates ./templates
COPY crates/zzzzops-app ./crates/zzzzops-app

RUN cargo build --release --locked -p zzzzops-app

FROM gcr.io/distroless/cc

COPY --from=builder /app/target/release/zzzzops-app /usr/local/bin/zzzzops-app

ENV PORT=8080
EXPOSE 8080
USER nonroot:nonroot

ENTRYPOINT ["/usr/local/bin/zzzzops-app"]
