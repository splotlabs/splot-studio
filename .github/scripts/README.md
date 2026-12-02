# Check public Studio downloads

Run this check from the Studio checkout for the intended stable tag. Use Python
3.8 or later, curl and the pinned Rust toolchain. Supply a directory that
contains the three finalized installers under their stable alias names.

```sh
python3 .github/scripts/verify_stable_downloads.py --tag v1.2.3 --installers /path/to/installers
```

The check uses the Studio release contract to get the alias names. It checks
the public GitHub URLs that the website uses. Each URL must redirect to
the asset for the specified release. The download must have the same size
and SHA-256 digest as the corresponding local installer.

The command exits with an error if any check fails. Save this result with the
release evidence. A failed check after publication cannot undo public downloads.

Run the local tests without a public release.

```sh
python3 -B .github/scripts/test_verify_stable_downloads.py
```
