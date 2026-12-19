# Packs both mods as .hmod files into dist\.
# The server mod's folder also holds client\, e2e\ and other non-mod files, and a .hmod must be a
# flat mod folder, so its files are staged into target\package\voicechat first.
# Not "Stop": Windows PowerShell treats the tools' informational stderr as a failure. Each step
# is checked by hand below.
$ErrorActionPreference = "Continue"
$root = $PSScriptRoot
$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null

$stage = Join-Path $root "target\package\voicechat"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
foreach ($f in "Cargo.toml", "Cargo.lock", "horizon-mod.toml", "README.md", ".gitignore", "icon.png", "src") {
    Copy-Item -Recurse (Join-Path $root $f) $stage
}
# Reuse the SDK already fetched for the root folder instead of downloading it again.
if (Test-Path (Join-Path $root ".horizon")) { Copy-Item -Recurse (Join-Path $root ".horizon") $stage }

foreach ($mod in @(@{ dir = $stage; id = "voicechat" }, @{ dir = (Join-Path $root "client"); id = "voicechat_client" })) {
    Push-Location $mod.dir
    try {
        # `build` packs the .hmod first, then compiles; only the pack is needed here (the launcher
        # compiles the source on install), so a compile step without SDK assets for this host is fine.
        cargo horizon-mod build 2>&1 | ForEach-Object { "$_" } | Where-Object { $_ -match "^Built|unexpected|error: [^s]" }
        $hmod = Join-Path $mod.dir "target\horizon-mod\$($mod.id).hmod"
        if (-not (Test-Path $hmod)) { throw "$($mod.id).hmod was not packed" }
        cargo horizon-mod check $hmod
        if ($LASTEXITCODE -ne 0) { throw "$($mod.id).hmod failed the package check" }
        Copy-Item $hmod $dist -Force
    } finally {
        Pop-Location
    }
}
Get-ChildItem $dist -Filter *.hmod | Select-Object Name, Length
