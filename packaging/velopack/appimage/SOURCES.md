# AppImage runtime sources

Velopack 1.2.161 uses the [Type 2 AppImage runtime][runtime] to start the
Linux package. Its x86-64 binary embeds commit
`3d17002ee2a519a288e28aeb7bc41af5f5adaf4e` and has SHA-256
`a2419dce47568395ae79c01ffa9a5a341dd339581352ff104d073527543177e5`.

The [runtime recipe][makefile] links musl, libfuse, squashfuse, Zstandard,
zlib and mimalloc statically. Its [dependency script][deps] builds
[squashfuse 0.5.2][squashfuse] and [libfuse 3.15.0][libfuse].
It applies the [upstream runtime patch][patch] to libfuse. The binary
reports Zstandard 1.5.6 and zlib 1.3.1. The [Alpine 3.21 build base][alpine]
lists [musl 1.2.5][musl] and [mimalloc 2.1.7][mimalloc]. The build records
available with the binary do not pin the Alpine package revisions.

This directory includes the upstream MIT notice, the component licence
texts and the location of the patched libfuse source. The Zstandard
notice is in the parent directory.

[runtime]: https://github.com/AppImage/type2-runtime/tree/3d17002ee2a519a288e28aeb7bc41af5f5adaf4e
[makefile]: https://github.com/AppImage/type2-runtime/blob/3d17002ee2a519a288e28aeb7bc41af5f5adaf4e/src/runtime/Makefile
[deps]: https://github.com/AppImage/type2-runtime/blob/3d17002ee2a519a288e28aeb7bc41af5f5adaf4e/scripts/common/install-dependencies.sh
[squashfuse]: https://github.com/vasi/squashfuse/tree/0.5.2
[libfuse]: https://github.com/libfuse/libfuse/tree/fuse-3.15.0
[patch]: https://github.com/AppImage/type2-runtime/blob/3d17002ee2a519a288e28aeb7bc41af5f5adaf4e/patches/libfuse/mount.c.diff
[alpine]: https://github.com/AppImage/type2-runtime/blob/3d17002ee2a519a288e28aeb7bc41af5f5adaf4e/scripts/docker/Dockerfile
[musl]: https://github.com/alpinelinux/aports/blob/5245849e14d213abe18d589b4b80d65793327940/main/musl/APKBUILD
[mimalloc]: https://github.com/alpinelinux/aports/blob/5a1a5dc3216a69e3cd66a57ee07cb5ef01b8be39/community/mimalloc2/APKBUILD
