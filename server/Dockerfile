FROM node:24-alpine
WORKDIR /app
RUN corepack enable
COPY package.json pnpm-lock.yaml ./
RUN pnpm install --prod --frozen-lockfile
COPY src ./src
# Named volumes inherit this ownership, so the unprivileged user can write the DB.
RUN mkdir /data && chown node:node /data
USER node
ENV NODE_ENV=production PORT=8090 DB_PATH=/data/remotedesk.db
EXPOSE 8090
CMD ["node", "src/index.js"]
