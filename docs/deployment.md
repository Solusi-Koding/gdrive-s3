# Deployment

gdrive-s3 is a single Rust binary plus a static console. Any Linux server with a reverse proxy in front of it will do.

## Build

```sh
cd frontend && pnpm install && pnpm build && cd ..
cd backend && cargo build --release
```

The server needs `backend/target/release/gdrive-s3`, the `frontend/build` folder, and a `backend/.env` (see [getting started](./getting-started.md)). In production, bind both listeners to loopback and put a reverse proxy in front:

```sh
S3_LISTEN=127.0.0.1:9000
ADMIN_LISTEN=127.0.0.1:9001
PUBLIC_URL=https://console.example.com
S3_PUBLIC_URL=https://s3.example.com
```

## Running as a service

Run the binary from the `backend/` folder so the relative paths in `.env` resolve. A systemd unit, for example:

```ini
[Unit]
Description=gdrive-s3
After=network-online.target

[Service]
WorkingDirectory=/opt/gdrive-s3/backend
ExecStart=/opt/gdrive-s3/backend/target/release/gdrive-s3
Restart=always
User=gdrive-s3

[Install]
WantedBy=multi-user.target
```

pm2, Docker, or any other supervisor works the same way.

## Reverse proxy

Both services listen on `127.0.0.1`. Point two hostnames at them, for example with nginx:

```nginx
server {
    server_name s3.example.com;
    client_max_body_size 0;
    proxy_request_buffering off;
    proxy_buffering off;
    location / {
        proxy_pass http://127.0.0.1:9000;
        proxy_set_header Host $host;
    }
}

server {
    server_name console.example.com;
    location / {
        proxy_pass http://127.0.0.1:9001;
        proxy_set_header Host $host;
    }
}
```

Keep the `Host` header intact on the S3 hostname: SigV4 signs it. Sign-in attempts are throttled per client address, taken from `X-Forwarded-For` (or `X-Real-IP`) when the request comes from a proxy on loopback, so make sure your proxy sets one of them. If the proxy reaches the server from another address, as Traefik does in Docker, list its network in `TRUSTED_PROXIES`, for example `TRUSTED_PROXIES=172.16.0.0/12`; otherwise all visitors share one limit. Disable request buffering and body size limits so large uploads stream through.

### Behind Cloudflare

Cloudflare rewrites the `Accept-Encoding` header that rclone signs; the server accounts for that. It also rejects request bodies over 100 MB on the Free and Pro plans, so large files must go up in parts. rclone only switches to multipart at 200 MB by default, so lower the threshold with `--s3-upload-cutoff 50M`. The console already sends files over 32 MB in parts.

## Backups

The SQLite database (`backend/data/gdrive-s3.db`) is the only index of which Drive file holds which part of which object. Back it up regularly, for example with `sqlite3 gdrive-s3.db ".backup backup.db"`. Without it the Drive files are anonymous blobs; their names include `bucket/key` to help manual recovery.
