# OpenlySub 0.9.6 Windows release procedure

The [Windows x64 workflow](../.github/workflows/windows-mvp.yml) runs manually and produces a portable ZIP for validation. Publishing a release is a separate step. The workflows inside `app/.github/` are upstream references.

## Prepare the source

- Check the workspace version in `app/Cargo.toml`, both workspace entries in `app/Cargo.lock` and the main window title in `app/src-tauri/tauri.conf.json`. Keep the identifier `io.github.openlysub`.
- Prepare the version-specific notes in GitHub Releases and review the [preflight checklist](../docs/release-preflight.md). Run the UI and Rust tests listed there.
- Build from the reviewed commit. The commands below use committed files only. Uncommitted edits are excluded.

## Build the portable ZIP

Run PowerShell 7 at the repository root with the MSVC x64 developer environment and the prerequisites from the Windows workflow. Use a fresh output directory.

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$commit = git rev-parse HEAD
$archive = Join-Path $env:TEMP "openlysub-$commit.tgz"
git archive --format=tar.gz --prefix="openlysub-$commit/" --output=$archive "${commit}:app"
$digest = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
./build/windows-mvp.ps1 -WorkRoot C:\jm -OutputDirectory ./dist -SourceArchive $archive -SourceArchiveSha256 $digest -SourceCommit $commit
```

Pass all three source arguments. Omitting the archive selects an upstream reference build. Check `BUILD-INFO.txt` against the commit and archive digest, then test the extracted ZIP on Windows.

## Prepare the assets

Keep the tested ZIP bytes unchanged. Use `OpenlySub-0.9.6-windows-x64.zip` as the public filename and generate `SHA256SUMS.txt` using that name. Verify the digest against the tested artifact and retain the bundled copyright and license notices.
