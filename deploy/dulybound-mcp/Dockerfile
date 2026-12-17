# syntax=docker/dockerfile:1
# dulybound-mcp (the hosted connector) → mcp.dulybound.org. Node, the
# agreements tools from npm (`@browserid-ng/agreements-mcp`, as a library).
# Built in CI and deployed by image, like dulybound. Build context = repo root.
FROM node:24-bookworm-slim@sha256:c86ecead9e55a5210ac1727de38a4ca840bf03dcaf34dc9749addbf383b1920c
WORKDIR /app
COPY mcp/package.json mcp/package-lock.json ./
RUN npm ci --omit=dev --no-audit --no-fund && mkdir -p /data
COPY mcp/server.mjs ./
# /data is the dokku storage mount: each hosted agent's identity file and state.
ENV NODE_ENV=production \
    PORT=5000 \
    DATA_DIR=/data
EXPOSE 5000
CMD ["node", "server.mjs"]
