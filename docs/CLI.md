# Analyze and validate files from the terminal

Use the engine from the same Studio build as the desktop app. These commands read
a local AV2 IVF or Annex B OBU file. They leave the source file unchanged.

- `analyze` reports the file's framing, byte identity, packet and OBU counts,
  and scan coverage.
- `validate` reports native Splot findings and the checks that ran. A complete
  run covers the checks available in this engine. It does not check every rule
  in the AV2 specification or decode the pictures.

Put an IVF file named `clip.ivf` and an OBU file named `clip.obu` in the current
directory. Run these commands.

```sh
splot-studio-engine analyze clip.ivf --json
splot-studio-engine validate clip.obu --strict --json --report validation.json
```

With `--json`, standard output contains one JSON result. Read diagnostics on
standard error. Omit `--json` for text on standard output. Use `--report FILE`
to save a JSON report. Select a new file name for each report. Studio refuses
to replace an existing file or the source. On Unix, Studio gives report files
only owner read and write permissions. The umask can remove these permissions.

If publication fails, standard error gives the reason. With `--json`, standard
output still contains the available evidence with status `infrastructure_failure`.
If `publication_failure` is `directory_sync_failed`, the engine installed the
report and could not sync the directory. If it is `installation_unconfirmed`,
the report can already exist.
Check the report before you retry. Use a new destination if you need to publish again.

Use `--strict` to make warnings fail the validation policy. Each finding keeps
its native severity. Use `--external-hls FILE` to supply up to 8,192 bytes of
Annex B sequence headers and operating point sets. Studio rejects other types
of external objects.

For scripted cancellation, add `--cancel-stdin`. Keep standard input open until
the command finishes. Send one byte or close standard input to request a stop.
If the engine receives the request before it commits delivery, it returns exit
code 130 and skips report publication. Standard output can contain evidence
from the work the engine completed. A request after report publication or
after the first byte on standard output can leave the completed result in
place. If standard output blocks, drain or close the pipe. To end the process
while standard output is blocked, terminate the CLI. A terminal interrupt can
end the process before it writes a result.

## Exit status

Handle the process exit code in scripts.

| Code | JSON status | Meaning |
| --- | --- | --- |
| 0 | `complete` | The scan completed, or validation finished and met the requested policy. |
| 1 | `infrastructure_failure` | The engine could not read the input, write the output, or complete another required operation. |
| 2 | `usage_error` | The command has invalid arguments or malformed external context. Argument errors can occur before a JSON result is available. |
| 3 | `policy_failed` | Validation finished. Its findings fail the requested policy. |
| 4 | `partial` | Malformed input or a processing limit prevented full coverage. The result can contain findings from the portion the engine checked. |
| 5 | `unsupported` | The engine cannot process this input or external context. |
| 130 | `cancelled` | The engine received a request to stop. |

## Read the result

Check `schema` before you use the JSON fields. The version is currently 1.
The envelope includes the engine version, exact codec revision, command, status,
and result. Packaged engines also include the Studio commit in `studio_build_commit`.
A dirty build adds `-dirty` to that commit. Development builds can omit the field.
The result uses the source base name. A digest identifies the bytes
the engine read. Check the digest's byte count against the source size when a
scan or validation stopped early.

For analyze, read `result.analysis` for scan evidence. If the engine could
not obtain scan evidence, read `result.failure`. For validate, check the
`kind` in `result.outcome` to distinguish validation evidence from a refusal.
Validation evidence includes the completion reason, coverage and finding counts.
Use `result.findings` for the retained findings. The summary records how many
findings the engine omitted when it reached its retention limit.
