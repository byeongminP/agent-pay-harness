# Build context is the repo root (see docker-compose.yml) so the proto is shared.
FROM node:22-bookworm-slim
WORKDIR /app
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ .
COPY proto/harness.proto proto/harness.proto
RUN npm run build
EXPOSE 3000
CMD ["npm", "start"]
