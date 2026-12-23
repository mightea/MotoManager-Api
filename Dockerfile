# Lint: droast --skip DF005 --skip DF007 Dockerfile
#   DF005: pinning apt package versions is impractical on Debian (point releases
#          vanish from the mirrors and break the build)
#   DF007: .dockerignore exists; droast flags COPY . regardless

# --- Build Stage ---
FROM rust:1.100-slim-bookworm AS builder

WORKDIR /app

# Install build dependencies
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    sqlite3 \
    && rm -rf /var/lib/apt/lists/*

# Copy manifests and pre-build dependencies to leverage Docker cache
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs
# Provide a dummy DATABASE_URL for dependency compilation if needed
RUN DATABASE_URL=sqlite:db.sqlite cargo build --release
RUN rm -f target/release/deps/moto_manager_api*

# Copy actual source code
COPY . .

# Build the application
# The compile-time sqlx macros are verified against this schema, so apply ALL
# migrations in order (globbing keeps it drift-proof as new ones are added) —
# not just an early subset, which would let dropped/renamed columns pass here
# yet fail at runtime against the real database.
RUN touch db.sqlite && \
    for f in migrations/*.sql; do echo "Applying $f"; sqlite3 db.sqlite < "$f"; done && \
    DATABASE_URL=sqlite:db.sqlite cargo build --release

# --- Runtime Stage ---
FROM debian:bookworm-slim

WORKDIR /app

# Install runtime dependencies:
#  - ca-certificates: HTTPS to allowlisted image sources (BMWBike import)
#  - libssl3: sqlx native-tls
#  - libstdc++6: required by libpdfium.so (present in the base image today,
#    but named explicitly so a slimmer base can't silently break PDF parsing)
#  - curl: pdfium download below + container healthchecks
#  - tesseract-ocr: OCR for scanned/photographed invoices in the part import
#    (its models are installed separately below)
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    libstdc++6 \
    curl \
    tesseract-ocr \
    && rm -rf /var/lib/apt/lists/*

# Standard (not "fast") German + English models — Debian's packages ship the
# fast ones, which misread part numbers on scanned invoices.
COPY scripts/install-tessdata.sh /tmp/install-tessdata.sh
RUN /tmp/install-tessdata.sh /usr/local/share/tessdata && rm /tmp/install-tessdata.sh
ENV TESSDATA_PREFIX=/usr/local/share/tessdata

# Download and install PDFium — required for document previews AND the
# invoice import's text extraction (a missing library is a hard error there).
# Arch-aware: TARGETARCH is set automatically by BuildKit (amd64/arm64);
# default to x64 for legacy builders.
ARG TARGETARCH
# bash with pipefail so a failed download can't be masked by tar's exit code
# (set -o pipefail needs bash — the default /bin/sh is dash and lacks it).
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
# Pinned release + sha256: pdfium is native code parsing untrusted uploads, so a
# changed upstream "latest" must never slip in silently. To bump: take the tag
# and the two asset digests from the release page (gh api
# repos/bblanchon/pdfium-binaries/releases/latest).
ARG PDFIUM_RELEASE=chromium/8218
ARG PDFIUM_SHA256_X64=56a043d7a70a28d990a6dad6a72c84f7587d41c5ed763c830da58e06e3fcbc3b
ARG PDFIUM_SHA256_ARM64=5acb4dcb2110d5e9fbaea2c8ce2b604418e3ad3a2ca56802a880ae47856d3f4a
RUN PDFIUM_ARCH=$([ "$TARGETARCH" = "arm64" ] && echo arm64 || echo x64) && \
    PDFIUM_SHA256=$([ "$PDFIUM_ARCH" = "arm64" ] && echo "$PDFIUM_SHA256_ARM64" || echo "$PDFIUM_SHA256_X64") && \
    curl -fsSL -o /tmp/pdfium.tgz "https://github.com/bblanchon/pdfium-binaries/releases/download/${PDFIUM_RELEASE}/pdfium-linux-${PDFIUM_ARCH}.tgz" && \
    echo "${PDFIUM_SHA256}  /tmp/pdfium.tgz" | sha256sum -c - && \
    tar -xz -C /usr/local/lib/ --strip-components=1 -f /tmp/pdfium.tgz lib/libpdfium.so && \
    rm /tmp/pdfium.tgz

# Ensure the library path includes /usr/local/lib
ENV LD_LIBRARY_PATH=/usr/local/lib

# Unprivileged runtime user. pdfium and tesseract parse attacker-supplied files;
# a memory-safety bug there must not run as root.
RUN groupadd -r -g 10001 app && useradd -r -u 10001 -g app -d /app -s /usr/sbin/nologin app && \
    mkdir -p /app/data /app/cache && chown app:app /app/data /app/cache
COPY docker-entrypoint.sh /app/docker-entrypoint.sh

# Copy the binary from the builder
COPY --from=builder /app/target/release/moto-manager-api /app/moto-manager-api
# Copy migrations (required for startup migration)
COPY --from=builder /app/migrations /app/migrations

# Set default environment variables
ENV DATABASE_URL=sqlite:/app/data/db.sqlite
ENV PORT=3001
ENV DATA_DIR=/app/data
ENV CACHE_DIR=/app/cache
ENV RUST_LOG=info
ENV ENABLE_REGISTRATION=false
# Automatic backups: DB snapshot (VACUUM INTO) + tar.gz of images/ & documents/,
# written to DATA_DIR/backups and monitorable/triggerable by admins in the webapp.
ENV BACKUP_ENABLED=true
ENV BACKUP_INTERVAL_HOURS=24
ENV BACKUP_KEEP=14
# Daily currency exchange-rate refresh from frankfurter.dev; false disables the
# background task (the admin "refresh" button keeps working).
ENV CURRENCY_REFRESH_ENABLED=true
# Invoice-import LLM (optional): set LLM_BASE_URL (e.g. http://10.0.0.2:8542/v1),
# LLM_MODEL and LLM_API_KEY at deploy time. Unset = deterministic parser only.

# Expose the API port
EXPOSE 3001

# Create volumes for persistent data
VOLUME ["/app/data", "/app/cache"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s \
    CMD curl -fsS http://localhost:${PORT:-3001}/api/health || exit 1

# Run the application. The entrypoint starts as root only to hand volumes that
# older (root-run) containers created over to the `app` user, then drops to it.
ENTRYPOINT ["/app/docker-entrypoint.sh"]
CMD ["/app/moto-manager-api"]
