# Puts the finished programs, the page and all licences into dist/zipwright-windows-x64.zip.
# Build them first: sh tools/release.sh
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$built = if ($env:CARGO_TARGET_DIR) { "$env:CARGO_TARGET_DIR/release" } else { "$root/target/release" }
# Nobody needs to know in which folder it was built.
foreach ($name in "zipwright.exe", "zipw.exe") {
    $inside = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes("$built/$name"))
    if ($inside.IndexOf($env:USERPROFILE, [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw "$name names a folder of this computer. Build it with tools/release.sh" }
}
$folder = "$root/dist/zipwright-windows-x64"
if (Test-Path $folder) { Remove-Item $folder -Recurse -Force }
New-Item -ItemType Directory -Force "$folder/licences" | Out-Null
Copy-Item "$built/zipwright.exe", "$built/zipw.exe", "$root/LICENSE" $folder
Copy-Item "$root/crates/app/assets/Inter-OFL.txt", "$root/THIRD-PARTY.md" "$folder/licences"
Copy-Item "$root/crates/engine/vendor/libdeflate/COPYING" "$folder/licences/libdeflate.txt"
$text = @'
Zipwright 0.1.1

zipwright.exe   the program with a window
zipw.exe        the same without a window: zipw --help

Start zipwright.exe and drop an archive on it (zip, RAR, 7z), or files and folders to pack them.
To open archives with it always: "Open archives with Zipwright always" on its first page.
With "Free it meanwhile" the archive is gone at the end.
More: https://github.com/diellirexhaj/zipwright
'@
Set-Content "$folder/README.txt" $text -Encoding utf8
$zip = "$folder.zip"
if (Test-Path $zip) { Remove-Item $zip }
# Compress-Archive writes backslashes into the names, which other systems do not understand.
& "$env:SystemRoot\System32\tar.exe" -a -c -f $zip -C "$root/dist" "zipwright-windows-x64"
Get-Item $zip | Select-Object Name, Length
