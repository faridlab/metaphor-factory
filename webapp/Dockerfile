# syntax=docker/dockerfile:1.7
#
# Admin panel (Vite + React + TS). Two-stage build: Node builder → nginx runtime.

FROM node:22-alpine AS builder
WORKDIR /app

RUN corepack enable

COPY package.json pnpm-lock.yaml* ./
RUN pnpm install --frozen-lockfile

COPY . .

# Vite bakes VITE_* into the bundle at build time. Pass the backend URL via
# `--build-arg VITE_API_BASE_URL=https://api.<your-domain>`.
ARG VITE_API_BASE_URL=https://api.example.com
ENV VITE_API_BASE_URL=${VITE_API_BASE_URL}
RUN pnpm build

FROM nginx:alpine AS runtime
COPY --from=builder /app/dist /usr/share/nginx/html
COPY nginx.conf /etc/nginx/conf.d/default.conf
EXPOSE 80
