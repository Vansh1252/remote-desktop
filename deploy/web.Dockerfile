# The web app, built, in Caddy. Built from the repo root (docker-compose.yml): it needs apps/desktop.
FROM node:24-alpine@sha256:deb5d6677935319519001805859a80efb24b45a7e9e291f574809f3b938eba6f AS app
WORKDIR /app
RUN corepack enable
COPY apps/desktop/package.json apps/desktop/pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY apps/desktop/index.html apps/desktop/tsconfig.json apps/desktop/tsconfig.node.json apps/desktop/vite.config.ts ./
COPY apps/desktop/public ./public
COPY apps/desktop/src ./src
RUN pnpm build

FROM caddy:2@sha256:ba5419d52b77fc3e52d78418342ed27f009d9d36dbae790d12a5dfbbde1b4ab7
COPY --from=app /app/dist /srv
