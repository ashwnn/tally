# Local verification gate — mirrors .github/workflows/ci.yml exactly.
# While GitHub Actions credits are unavailable this IS the project quality gate;
# run it before pushing. Requires cargo-audit (cargo install cargo-audit) and npm.
param(
    [switch]$SkipSite
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    Write-Host '==> cargo fmt --check' -ForegroundColor Cyan
    cargo fmt --check
    if ($LASTEXITCODE -ne 0) { throw 'cargo fmt failed' }

    Write-Host '==> cargo clippy --locked --all-targets -- -D warnings' -ForegroundColor Cyan
    cargo clippy --locked --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw 'cargo clippy failed' }

    Write-Host '==> cargo test --locked (includes visual layout audit)' -ForegroundColor Cyan
    cargo test --locked
    if ($LASTEXITCODE -ne 0) { throw 'cargo test failed' }

    Write-Host '==> cargo audit' -ForegroundColor Cyan
    cargo audit
    if ($LASTEXITCODE -ne 0) { throw 'cargo audit failed' }

    if (-not $SkipSite) {
        Write-Host '==> site: npm ci && npm run build' -ForegroundColor Cyan
        Push-Location (Join-Path $root 'site')
        try {
            npm ci
            if ($LASTEXITCODE -ne 0) { throw 'npm ci failed' }
            npm run build
            if ($LASTEXITCODE -ne 0) { throw 'npm run build failed' }
        } finally {
            Pop-Location
        }
    }

    Write-Host 'All local verification gates passed.' -ForegroundColor Green
} finally {
    Pop-Location
}
