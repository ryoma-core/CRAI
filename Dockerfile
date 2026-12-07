FROM node:22-bookworm-slim AS frontend-build
WORKDIR /app
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run lint && npm run build

FROM nginx:1.27-alpine AS frontend-runtime
COPY --from=frontend-build /app/dist /usr/share/nginx/html
COPY nginx.conf /etc/nginx/conf.d/default.conf
EXPOSE 80

FROM rust:1.88-bookworm AS backend-build
WORKDIR /app
COPY backend/Cargo.toml backend/Cargo.lock ./
COPY backend/src ./src
# context_builder.rs includes the repository-level permanent Agent engineering rules.
# Preserve the source-relative ../../docs path used by include_str! during Docker builds.
COPY docs/engineering/AGENT_ENGINEERING_RULES.md /docs/engineering/AGENT_ENGINEERING_RULES.md
COPY backend/evaluation ./evaluation
RUN cargo test --locked
RUN cargo check --locked
RUN cargo build --release --locked

FROM scratch AS frontend-artifact
COPY --from=frontend-build /app/dist /dist

FROM scratch AS backend-artifact
COPY --from=backend-build /app/target/release/crai-backend /crai-backend
