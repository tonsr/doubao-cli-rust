# 多阶段构建：Rust 编译 → 运行态只带一个二进制
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev gcc
WORKDIR /src
COPY Cargo.toml build.rs ./
COPY src ./src
COPY qjs-src ./qjs-src
COPY qjs-build.sh ./
RUN mkdir -p assets && cargo build --release --bin rt-poc

FROM alpine:3.20
RUN apk add --no-cache ca-certificates curl
COPY --from=build /src/target/release/rt-poc /usr/local/bin/rt-poc
ENV RT_HOME=/data
VOLUME ["/data"]
WORKDIR /data
ENTRYPOINT ["rt-poc"]
