# CRAI reproducible build images.
# This Dockerfile builds artifacts only; it does not start CRAI services.

FROM node:22-bookworm-slim AS frontend-build
WORKDIR /app
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

FROM rust:1.88-bookworm AS backend-build
WORKDIR /app
COPY backend/Cargo.toml backend/Cargo.lock ./
COPY backend/src ./src
COPY backend/evaluation ./evaluation
RUN cargo test --locked
RUN cargo check --locked
RUN cargo build --release --locked

FROM scratch AS frontend-artifact
COPY --from=frontend-build /app/dist /dist

# Artifact image only. Runtime configuration, persistent volumes, and
# llama.cpp connectivity are intentionally outside this build-only target.
FROM scratch AS backend-artifact
COPY --from=backend-build /app/target/release/crai-backend /crai-backend
