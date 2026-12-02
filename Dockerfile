FROM rust:1-slim AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

# glibc and CA certificates, no shell; runs as an unprivileged user.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/imap-caldav-event-sync /usr/local/bin/imap-caldav-event-sync
ENTRYPOINT ["/usr/local/bin/imap-caldav-event-sync"]
