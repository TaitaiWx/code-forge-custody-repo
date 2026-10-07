# Multi-stage build: build the React bundle, build the Go binary with the
# bundle embedded, then ship a minimal final image.

# ---- Stage 1: web ----
FROM node:20-alpine AS web
WORKDIR /web
RUN corepack enable && corepack prepare pnpm@latest --activate
COPY web/package.json web/pnpm-lock.yaml* ./
RUN pnpm install --frozen-lockfile || pnpm install
COPY web/ ./
RUN pnpm build

# ---- Stage 2: backend ----
# Pin to a Go version that matches backend/go.mod (must be >= the `go x.y`
# directive there). Bump both together when upgrading.
FROM golang:1.26-alpine AS backend
WORKDIR /src
RUN apk add --no-cache git
# Copy module files first for better caching.
COPY backend/go.mod backend/go.sum ./
RUN go mod download
COPY backend/ ./
# Drop in the freshly-built web bundle so go:embed picks it up.
RUN rm -rf internal/web/dist/assets internal/web/dist/index.html && \
    mkdir -p internal/web/dist && touch internal/web/dist/.gitkeep
COPY --from=web /web/dist/ internal/web/dist/
# Static binary; no CGO (modernc/sqlite is pure Go).
ARG VERSION=docker
RUN CGO_ENABLED=0 go build \
      -ldflags="-s -w -X github.com/fengwenxuan/forged/internal/version.Version=${VERSION}" \
      -o /out/forged \
      ./cmd/forged

# ---- Stage 3: runtime ----
FROM alpine:3.20
RUN apk add --no-cache ca-certificates git tini && \
    addgroup -S forged && adduser -S -G forged -h /data forged
COPY --from=backend /out/forged /usr/local/bin/forged
USER forged
WORKDIR /data
VOLUME ["/data"]
EXPOSE 8080 2222
ENV FORGED_DATA_DIR=/data \
    FORGED_HTTP_ADDR=:8080 \
    FORGED_SSH_ADDR=:2222 \
    FORGED_BACKUP_SCHEDULE_HOURS=24 \
    FORGED_BACKUP_RETAIN=7
ENTRYPOINT ["/sbin/tini", "--", "/usr/local/bin/forged"]
CMD ["serve"]
