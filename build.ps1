# Builds recorder.exe and viewer.exe (release). Output: D:\Dev\BuildArtifacts\CommunityDesktopStream\release
# Uses the Rust toolchain in %USERPROFILE%\.cargo and MinGW in D:\Dev\Tools\mingw64 without touching the global PATH.
$ErrorActionPreference = 'Stop'
$env:PATH = "$env:USERPROFILE\.cargo\bin;D:\Dev\Tools\mingw64\bin;$env:PATH"
Push-Location $PSScriptRoot
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    Get-Item "D:\Dev\BuildArtifacts\CommunityDesktopStream\release\recorder.exe",
             "D:\Dev\BuildArtifacts\CommunityDesktopStream\release\viewer.exe" | Select-Object FullName, Length
} finally { Pop-Location }
