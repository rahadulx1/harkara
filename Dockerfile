# docker build -t harkara .
# docker run --rm -v "$PWD:/work" harkara run collection.json -e environment.json
FROM rust:1-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends build-essential cmake pkg-config && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p harkara-cli

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/harkara /usr/local/bin/harkara
RUN useradd --create-home harkara
USER harkara
WORKDIR /work
ENTRYPOINT ["harkara"]
