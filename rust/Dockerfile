# The Rust build of running-coach: one static-ish Rust binary plus the small Python Garmin sidecar.
# Build from the repository root:   docker build -f rust/Dockerfile -t running-coach-rust .
# Same volume layout, port and environment variables as the Python image (see docker-compose.yml); not published by
# .github/workflows/docker-publish.yml (that one still builds the root Dockerfile and tags :latest).
#
# NOTE: written during the rewrite on a machine without Docker; it has not been built yet. First thing to run.

FROM node:20-slim AS frontend-build
WORKDIR /frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ .
RUN npm run build

FROM rust:1-bookworm AS rust-build
WORKDIR /src
# Dependencies first, so a source-only change does not rebuild them.
COPY rust/app/Cargo.toml rust/app/Cargo.lock ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked ; rm -rf src
COPY rust/app/ ./
RUN touch src/main.rs && cargo build --release --locked

# Same Debian release as the build stage, so the binary's glibc matches. Python is only for the Garmin sidecar.
FROM python:3.12-slim-bookworm
WORKDIR /app

RUN pip install --no-cache-dir garminconnect==0.3.2

ENV PORT=8000 \
    BIND_HOST=0.0.0.0 \
    RC_SIDECAR_PYTHON=python \
    GARMIN_SIDECAR_SCRIPT=/app/sidecar/garmin_sidecar.py \
    STATIC_DIR=/app/static \
    FRONTEND_DIST=/app/frontend/dist

COPY --from=rust-build /src/target/release/run_original /usr/local/bin/running-coach
COPY rust/sidecar/garmin_sidecar.py /app/sidecar/garmin_sidecar.py
COPY static/ /app/static/
COPY --from=frontend-build /frontend/dist /app/frontend/dist

RUN mkdir -p /data

EXPOSE 8000

CMD ["running-coach"]
