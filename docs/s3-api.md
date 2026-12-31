# S3 API

## Supported operations

| Area | Operations |
|---|---|
| Buckets | ListBuckets, CreateBucket, DeleteBucket, HeadBucket, GetBucketLocation, GetBucketVersioning (always unversioned) |
| Listing | ListObjects v1 and v2 (prefix, delimiter, pagination, `encoding-type=url`) |
| Objects | PutObject, GetObject (Range, conditional headers, `response-*` overrides), conditional writes with `If-None-Match: *`, HeadObject, DeleteObject, DeleteObjects, CopyObject |
| Multipart | CreateMultipartUpload, UploadPart, CompleteMultipartUpload, AbortMultipartUpload, ListParts, ListMultipartUploads |

Multipart uploads that receive no new part for 7 days are discarded.

Not implemented: versioning, ACLs and bucket policies, object lock, lifecycle rules, UploadPartCopy, server-side encryption.

## Authentication

AWS Signature Version 4, both in the `Authorization` header and as presigned URLs. Streaming uploads with `aws-chunked` bodies (`STREAMING-AWS4-HMAC-SHA256-PAYLOAD`) are supported, and every chunk signature is verified.

Access keys belong to a user and only see that user's buckets. Create them on the **Access keys** page, or set `S3_ACCESS_KEY` / `S3_SECRET_KEY` for a root key owned by the platform admin.

## Addressing

Path-style (`https://s3.example.com/bucket/key`) works out of the box. Set `S3_DOMAIN=s3.example.com` and a wildcard DNS record to also accept virtual-host style (`https://bucket.s3.example.com/key`). Sign requests with the region in `S3_REGION` (default `us-east-1`).

## Clients

AWS CLI:

```sh
aws --endpoint-url https://s3.example.com s3 ls
```

rclone (`~/.config/rclone/rclone.conf`):

```ini
[gdrive-s3]
type = s3
provider = Other
endpoint = https://s3.example.com
access_key_id = <ACCESS_KEY>
secret_access_key = <SECRET_KEY>
region = us-east-1
force_path_style = true
# Needed behind Cloudflare, which rejects request bodies over 100 MB
upload_cutoff = 50M
```

restic:

```sh
export AWS_ACCESS_KEY_ID=<ACCESS_KEY> AWS_SECRET_ACCESS_KEY=<SECRET_KEY>
restic -r s3:https://s3.example.com/backups init
```

SDKs: point the endpoint at your server and enable path-style addressing (`forcePathStyle: true` in the JavaScript SDK, `addressing_style: path` in boto3) unless you configured `S3_DOMAIN`.
