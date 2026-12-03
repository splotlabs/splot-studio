# Release signing

Every stable release requires Ed25519 update manifest signatures for all targets.
See [Update manifest and key rotation](#update-manifest-and-key-rotation).

Platform signing is optional and requires an explicit `cargo xtask managed-package --signed`
on a provisioned runner. The stable workflow uses `--release` for platform-unsigned
packages. The optional signed build does not replace the required Ed25519 signatures.

## Optional Windows Authenticode

1. Provision an Authenticode certificate with a provider-backed private key.
2. Install its certificate in the release account's `CurrentUser\My` store.
3. Give this account access to the key in the provider.
4. Set `SPLOT_WINDOWS_CERT_SHA1` to the certificate thumbprint.
5. Set `SPLOT_WINDOWS_TIMESTAMP_URL` to the provider's RFC 3161 endpoint.
6. Install the Windows SDK. Set `SPLOT_SIGNTOOL` if SignTool is outside `PATH`.

The protected release runner must have unattended access to the signing key.
The signed build checks the staged FFmpeg tools against their build manifest.
It signs them before Velopack processes the payload. The package check compares
the resulting signed files byte for byte with the staged copies.
Velopack signs the other payload executables, DLLs and updater helpers before it creates the full package.
It signs Setup after it adds the full package. The release check compares Setup's embedded package with the separate full package.
It also checks the signer and timestamp on all applicable PE files.
SmartScreen reputation can still affect the first launch. [Microsoft SignTool documentation](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)

## Optional macOS Developer ID and notarization

Provision a Developer ID Application certificate, a Developer ID Installer certificate and an App Store Connect team API key.
Use both certificates from the same Apple team.

1. Set `SPLOT_MAC_APP_IDENTITY` and `SPLOT_MAC_INSTALLER_IDENTITY` to the full certificate names.
2. Set `SPLOT_MAC_APP_P12_BASE64` and `SPLOT_MAC_INSTALLER_P12_BASE64` to Base64-encoded PKCS#12 files.
3. Set `SPLOT_MAC_APP_P12_PASSWORD` and `SPLOT_MAC_INSTALLER_P12_PASSWORD` to their passwords.
4. Set `SPLOT_MAC_NOTARY_KEY_BASE64` to the Base64-encoded `.p8` file.
5. Set `SPLOT_MAC_NOTARY_KEY_ID` and `SPLOT_MAC_NOTARY_ISSUER` from App Store Connect.
6. Run the wrapper on a disposable macOS release runner.

```sh
python3 packaging/velopack/sign.py mac-ci --stage "$stage"
```

The wrapper uses a temporary keychain with a notarization profile.
The signing tools use that keychain by path. The wrapper removes it when the command exits.
For a provisioned runner, set `SPLOT_MAC_NOTARY_PROFILE` and, if necessary, `SPLOT_MAC_KEYCHAIN`.
Make the Installer certificate available to `productsign`.

The build signs the engine, `ffmpeg` and `ffprobe` before Velopack processes the bundle.
Velopack adds UpdateMac and signs the app recursively with hardened runtime, timestamp and empty entitlements.
It notarizes and staples the app before it creates the full package.
The managed build reuses the Velopack component in the current-user installer.
It signs, notarizes and staples that installer after the rebuild.
The release check assesses final installer bytes and the app in each distribution with Apple's tools.
The release check reads both notarization logs and rejects warnings that refer to FFmpeg tools.
A notarization failure stops the lane. [Apple notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow/)

## Update manifest and key rotation

Use OpenSSL 3 or later and owner-provisioned Ed25519 keys.
Set the repository variable `SPLOT_STUDIO_UPDATE_KEYS` to the public keys.
Use one `<key-id> <32-byte-public-key-in-hex>` entry per line.
The workflow supplies the same public keys to the app build and to the publisher.
Set the `SPLOT_UPDATE_SIGNING_KEY_BASE64` secret in `studio-sign-update`.
Set `SPLOT_UPDATE_SIGNING_KEY_BASE64_2` during key rotation.
The workflow decodes each key to a temporary file before it invokes the signer.
Set these variables only in the manifest signing process.

- `SPLOT_UPDATE_SIGNING_KEY_FILE` points to a temporary file with the private key in PEM format.
- `SPLOT_UPDATE_SIGNING_KEY_ID` identifies the public key that the build trusts.
- `SPLOT_UPDATE_SIGNING_KEY_FILE_2` and `SPLOT_UPDATE_SIGNING_KEY_ID_2` enable a second signature during rotation.

Run `sign.py manifest <directory> <version> <channel> <target-triple>` after the platform checks.
It signs the exact manifest bytes with the Studio update domain prefix.
Use `sign.py verify-manifest` with the same arguments in the publisher. It needs only the public keys.
Studio authenticates the update feed and full package through this manifest on every target.
The installer alias uses the exact finalized installer bytes.

To rotate the update key, first ship a build that trusts both public keys.
Sign releases with both keys during the transition.
Keep the old signature while supported clients still rely on its key.
Remove the old key from new builds after those clients migrate.
For optional platform signing, update the identity or thumbprint after certificate rotation.

Keep secrets out of pull requests, logs and release assets.
Before the first release, install and update the platform-unsigned distributions on clean Windows
and macOS systems. On macOS, download through a browser to exercise quarantine and Gatekeeper.
Verify the exact installer that the workflow will publish.
