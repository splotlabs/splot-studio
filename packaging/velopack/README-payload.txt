Splot Studio

BUILD.json records the app version, source commit, platform and FFmpeg build.
LICENSE.md, THIRD-PARTY-NOTICES.md and the licenses directory contain the
licence information. The ffmpeg directory contains the FFmpeg build manifest
and the instructions to get its source.

Studio keeps its settings and local records in a separate per-user folder.
Keep the engine and the bundled FFmpeg tools with the app.

Studio writes video-only AV2. It does not copy audio, subtitles or other
tracks from the source.
