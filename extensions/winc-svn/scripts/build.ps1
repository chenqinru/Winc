param(
    [Parameter(Mandatory)][string]$Target,
    [Parameter(Mandatory)][string]$Destination
)
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path "$PSScriptRoot/..").Path
$build = "$project/target"
cargo build --locked --release --manifest-path "$project/Cargo.toml" --target-dir $build --target $Target
if ($LASTEXITCODE -ne 0) { throw "winc-svn build failed with $LASTEXITCODE" }

New-Item -ItemType Directory -Force $Destination, "$Destination/locales", "$Destination/icons" | Out-Null
Copy-Item "$build/$Target/release/winc-svn.exe" $Destination -Force
$manifest = [IO.File]::ReadAllText("$project/plugin.json")
$manifest = $manifest.Replace('${plugin:dir}/winc-svn"', '${plugin:dir}/winc-svn.exe"')
[IO.File]::WriteAllText("$Destination/plugin.json", $manifest, [Text.UTF8Encoding]::new($false))
Copy-Item "$project/locales/*.json" "$Destination/locales" -Force
Copy-Item "$project/icons/*.svg" "$Destination/icons" -Force
