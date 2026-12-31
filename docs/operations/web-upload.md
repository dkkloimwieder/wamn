# Web clients

`wamn web upload` writes built browser files to an S3 or Google Cloud Storage bucket.
It pulls the platform UI from its pinned registry artifact.
Application uploads pull a pinned standalone web artifact from the registry.
It does not build files or change edge routing.
[services/cli/src/web.rs](../../services/cli/src/web.rs) defines the arguments and output.
[crates/release/src/web_artifact/upload.rs](../../crates/release/src/web_artifact/upload.rs) owns the upload behavior.

## Build and push

`wamn web build` builds one package's browser files with Vite through `pnpm run build`.
First, run `wamn build` for that package to generate its contract and client bindings.
Run `pnpm install` at the repository root before the web build.
Set `PACKAGE_DIR` to the application source directory.
Set `WAMN_REGISTRY` to the org registry origin.
Set `WAMN_REGISTRY_AUTH_FILE` to the credential file path.
If the registry uses private CAs, set `WAMN_OCI_CA_PATHS` to the colon-separated PEM file paths.
Run these commands from the repository root.

```bash
wamn web build --package "$PACKAGE_DIR"
wamn web push --package "$PACKAGE_DIR"
```

The build writes `packages/target/wamn/<package>/web-artifact/dist/` and `web.json` beside it.
The compiled `wamn.json` must match the digest in the finished build’s fingerprint.
The build refuses a different digest or a package without `client_package`, and names the package.
The build refuses a missing or empty `version` in the package's `web/package.json`, and names that file.
`web.json` contains four fields:

- `client_package`: The client name from the compiled manifest.
- `version`: The version from the package's `web/package.json`.
- `package`: `<id>@<package version>` from the compiled manifest.
- `contract_digest`: The digest of the canonical package manifest.

Web source edits need only another `wamn web build` against that recorded contract.
This command updates the web artifact.
`wamn build` builds package components without Vite.
Package artifacts contain no web layer or browser files.

The push packs `dist/` and canonical `web.json` into one tar layer in an OCI artifact.
The tar sorts paths and fixes file modes, timestamps, and owners.
It includes no host names and refuses links and special files.
The OCI artifact type is `application/vnd.wamn.web.v1`.
The layer media type is `application/vnd.wamn.web.v1.tar`, and the configuration is the OCI empty JSON object.
The artifact digest is the SHA-256 of the canonical OCI image manifest.

The tag is `<package id>-web-<web version>` in `<org-origin>/wamn/packages`.
The package id comes from `web.json`'s `package`, and the web version comes from its `version`.
An existing tag with the same digest returns `AlreadyPresent` without writes.
An existing tag with different content refuses and names the tag and both digests.
For a UI change, change only the version in `web/package.json` to an unused web version before the build.
The push uses the existing registry client and Docker credential reader.
The client uses plain HTTP for loopback addresses.
For an anonymous push, the credential file must explicitly contain `{"auths":{"<registry>":{}}}`.

`wamn web upload --platform-ui` pulls the separate platform UI artifact by digest.

## Arguments

The [wamn binary](../../services/cli/src/bin/wamn.rs) exposes these two forms:

```text
wamn web upload --web sha256:<64 lowercase hex digits> --bucket <bucket URL>
wamn web upload --platform-ui sha256:<64 lowercase hex digits> --bucket <bucket URL>
```

| Input | Package clients | Platform UI |
| --- | --- | --- |
| `--web` | Required digest of the web artifact | Refused |
| `WAMN_REGISTRY` | Org registry origin | Platform registry origin |
| `--bucket` | Required | Required |
| `--platform-ui` | Omit | Required digest of the platform UI artifact |

A bucket URL uses `s3://<bucket>[/<prefix>]` or `gs://<bucket>[/<prefix>]`.
The optional prefix adds a directory before the upload path.
The [storage adapter](../../crates/storage/src/publication.rs) reads `AWS_*` variables for S3.
For Google Cloud Storage, it reads `GOOGLE_*` variables and Application Default Credentials, the credentials that Google client libraries use.
The caller needs access to create objects in the bucket.
The upload does not create the bucket or grant public access.
[Deployment](deployment.md#web-client-files) owns serving and routing prerequisites.

## Platform UI

Use the `platformUi` manifest digest from the prepared chart's `values.yaml`.
The platform build publishes this artifact in `<registry>/wamn/platform-ui`.
Set `WAMN_REGISTRY` to the platform registry origin used for publication.
Use the explicit registry host as the key in the credential file.
If the origin is a bare Docker Hub namespace, use `docker.io` as the key.
Supply registry credentials and bucket credentials to the upload process.
The upload needs no checkout, chart directory, pnpm installation, or local build output.

```bash
wamn web upload --platform-ui sha256:<64 lowercase hex digits> --bucket gs://example-web
```

Use the bucket from your installation values.
For a prefix, pass a bucket URL such as `gs://example-web/prefix`.
The destination is `<prefix>/platform-ui/sha256-<hex>/`.
The artifact contains UI files and UI metadata only.
The uploader makes sure that the manifest and tar layer match their digests before any bucket write.
It refuses application artifacts and invalid UI metadata.

The uploader writes no deployment configuration.
The Rust web front generates `config.json` from the live release.
An existing index marks a complete shared upload.
A repeated upload prints `present` for the shared files.
A different artifact digest selects a different shared prefix.

## Package clients

Upload the artifact first. Then set its digest in `client.web` of the environment document and run `wamn env apply`.
The apply [makes the new client live](deployment.md#web-client-files) without a deploy. An app rollback keeps the client.
To go back to an older client, apply its digest again. You do not upload it again if its files are still in the bucket.
Use the same artifact repository and registry credentials as `wamn web push`:

```bash
wamn web upload --web sha256:<64 lowercase hex digits> \
  --bucket gs://example-web/prefix
```

The uploader makes sure that the manifest and tar layer match their digests before any bucket write.
It refuses an artifact with another type or layer media type.
The package id comes from `web.json`'s `package`, which contains `<id>@<version>`.
The destination is `<prefix>/clients/<package id>/<web digest hex>/`.
The hexadecimal portion excludes `sha256:`.
No environment coordinate or release digest selects the upload root.
Two environments with the same web digest use the same root.

The web front generates `/<project>/<app>/config.json` from the live release and the applied client version.
Its fields are `org`, `org_host`, `project`, `release`, and `web`.
The `org_host` field gives the hostname of the org landing page.
The mount also serves the index, assets, and any `sw.js` file from the selected bundle.
The uploaded files contain no deployment coordinates.

The command prints `<package> <bucket URL>/<root>/ written` after the first complete upload.
An existing `index.html` marks a complete upload.
Another upload prints `present` and writes nothing.

## Object writes and errors

Both upload modes write `index.html` last.
Both modes upload only the files from the artifact.
The web front generates deployment configuration when a browser requests it.
Each write creates a new object and never replaces an existing object.
A failed upload can leave objects behind. The command performs no rollback.
A retry after a partial upload keeps each existing object whose bytes are equal, and refuses an object with other bytes.

[The web archive reader](../../crates/release/src/web_artifact/upload.rs) accepts `index.html`, the service worker `sw.js`, and files under `assets/`.
The web front gives pinned assets `Cache-Control: public, max-age=31536000, immutable`.
The index and `sw.js` carry `Cache-Control: no-cache`.
The web front also marks generated `config.json` as `no-cache`.
The accepted extensions are `html`, `js`, `css`, `json`, `map`, `svg`, `png`, `ico`, `woff2`, and `woff`.

The [CLI](../../services/cli/src/web.rs) and [upload implementation](../../crates/release/src/web_artifact/upload.rs) report these errors:

| Error text | Cause or action |
| --- | --- |
| `--bucket must be s3://<bucket>[/<prefix>] or gs://<bucket>[/<prefix>]` | Use one of the two supported bucket schemes. |
| `unsupported web artifact path <path>` | Keep built files under `assets/`, except for `index.html` and `sw.js`. The web front generates `config.json`. |
| `the build wrote <path>, which has no declared content type` | Use a supported file extension. |
| `write <key>; an existing object with other bytes is never replaced` | An earlier upload wrote other bytes under this upload path. Inspect the object before you delete it. |
| `write <key>; an existing object is never replaced` | Inspect the underlying storage error. Missing access or a failed storage request can cause this error. |

Argument errors and upload failures return a nonzero exit status.
The command has no overwrite, delete, or resume flag.
[Platform UI deployment](deployment.md#platform-ui-files) owns the public host and control routing after upload.
