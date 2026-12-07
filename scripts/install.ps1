<#
.SYNOPSIS
    Universal Windows installer for Menyoo DX12 (`dxgi.dll` drop-in proxy + standalone preview).
.DESCRIPTION
    Builds `dxgi.dll` and `menyoo-preview.exe`, stages `menyooStuff/` (config, 32 studio preview
    PNGs, Fonts, Sounds, saves, and `rvas.example.json`), and installs drop-in `dxgi.dll` into
    any DirectX 12 game or runner folder -- or launches the standalone desktop preview window.
.EXAMPLE
    .\scripts\install.ps1 -Interactive
.EXAMPLE
    .\scripts\install.ps1 -GameDir "C:\Games\MyDX12Game"
.EXAMPLE
    .\scripts\install.ps1 -LaunchPreview
.EXAMPLE
    .\scripts\install.ps1 -Uninstall -GameDir "C:\Games\MyDX12Game"
#>
param(
    [string]$GameDir = "",
    [string]$InstallDir = "",
    [switch]$Interactive,
    [switch]$Uninstall,
    [switch]$SkipBuild,
    [switch]$LaunchPreview,
    [switch]$AllowCoopFirewall,
    [switch]$RemoveCoopFirewall
)

$ErrorActionPreference = 'Stop'
$RepoRoot = (Resolve-Path -LiteralPath (Split-Path -Parent $PSScriptRoot)).Path

function Copy-TreeLiteral([string]$SrcDir, [string]$DstDir) {
    if (-not $SrcDir -or (-not (Test-Path -LiteralPath $SrcDir -PathType Container))) { return }
    if (-not (Test-Path -LiteralPath $DstDir -PathType Container)) {
        New-Item -ItemType Directory -Path $DstDir -Force | Out-Null
    }
    foreach ($item in @(Get-ChildItem -LiteralPath $SrcDir -Force -ErrorAction SilentlyContinue)) {
        $dstPath = Join-Path $DstDir $item.Name
        if ($item.PSIsContainer) {
            Copy-TreeLiteral $item.FullName $dstPath
        } else {
            if (Test-Path -LiteralPath $dstPath -PathType Leaf) {
                try {
                    $fi = Get-Item -LiteralPath $dstPath -Force -ErrorAction SilentlyContinue
                    if ($fi -and $fi.IsReadOnly) { $fi.IsReadOnly = $false }
                } catch {}
            }
            Copy-Item -LiteralPath $item.FullName -Destination $dstPath -Force
        }
    }
}

function Unblock-MenyooFiles([string]$RootDir) {
    if (-not $RootDir -or (-not (Test-Path -LiteralPath $RootDir -PathType Container))) { return }
    try {
        foreach ($f in @(Get-ChildItem -LiteralPath $RootDir -Recurse -File -ErrorAction SilentlyContinue | Where-Object {
            ($_.Extension -match '^\.(dll|exe|ps1|cmd|bat|json)$')
        })) {
            try { Unblock-File -LiteralPath $f.FullName -ErrorAction SilentlyContinue } catch {}
        }
    } catch {}
}

function Copy-ProxyDllSafe([string]$SrcDll, [string]$DstDll, [string]$TargetDir) {
    if (Test-Path -LiteralPath $DstDll -PathType Leaf) {
        try {
            $fi = Get-Item -LiteralPath $DstDll -Force -ErrorAction SilentlyContinue
            if ($fi -and $fi.IsReadOnly) {
                $fi.IsReadOnly = $false
                Write-Host "[Repair] Cleared Read-Only attribute on existing $DstDll" -ForegroundColor Yellow
            }
        } catch {}
    }
    try {
        Copy-Item -LiteralPath $SrcDll -Destination $DstDll -Force -ErrorAction Stop
    } catch {
        $lockers = @()
        try {
            $normDir = $TargetDir.TrimEnd('\') + '\'
            foreach ($p in @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)) {
                if ($p.ExecutablePath -and $p.ExecutablePath.StartsWith($normDir, [System.StringComparison]::OrdinalIgnoreCase)) {
                    $lockers += ("{0} (PID {1})" -f $p.Name, $p.ProcessId)
                }
            }
        } catch {}
        Write-Host ""
        Write-Host "  [!] FAILED TO WRITE '$DstDll' (file is locked or access denied)!" -ForegroundColor Red
        if ($lockers.Count -gt 0) {
            Write-Host ("      Running process locking this folder: {0}" -f ($lockers -join ", ")) -ForegroundColor Yellow
        }
        Write-Host "      Close your running game/runner completely (check Task Manager) and re-run Install-Menyoo.cmd." -ForegroundColor Yellow
        Write-Host "      (If installed under Program Files, right-click Install-Menyoo.cmd -> Run as Administrator.)" -ForegroundColor Yellow
        Write-Host ""
        throw "Could not copy dxgi.dll to '$DstDll': $($_.Exception.Message)"
    }
}

$COOP_FW_RULE_NAME = "Menyoo DX12 P2P Co-Op (UDP 7788/27016)"

function Test-IsAdministrator {
    try {
        $id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
        $pr = New-Object System.Security.Principal.WindowsPrincipal($id)
        return $pr.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
    } catch {
        return $false
    }
}

function Test-CoopFirewallRuleExists {
    try {
        $null = & netsh advfirewall firewall show rule name="$COOP_FW_RULE_NAME" 2>$null
        return ($LASTEXITCODE -eq 0)
    } catch {
        return $false
    }
}

function Invoke-CoopFirewallRule([switch]$Remove) {
    if (-not (Test-IsAdministrator)) {
        $flag = if ($Remove) { "-RemoveCoopFirewall" } else { "-AllowCoopFirewall" }
        Write-Host ""
        if ($Remove) {
            Write-Host "  [Firewall] Requesting Administrator permission to remove '$COOP_FW_RULE_NAME'..." -ForegroundColor Yellow
        } else {
            Write-Host "  [Firewall] Requesting Administrator permission to allow Co-Op UDP ports 7788 & 27016..." -ForegroundColor Cyan
        }
        try {
            $argList = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"", $flag)
            $proc = Start-Process -FilePath "powershell.exe" -ArgumentList $argList -Verb RunAs -Wait -PassThru
            if ($proc.ExitCode -eq 0) {
                if ($Remove) {
                    Write-Host "  [Firewall] Removed Windows Firewall rule '$COOP_FW_RULE_NAME'." -ForegroundColor Green
                } else {
                    Write-Host "  [Firewall] Allowed Inbound & Outbound UDP 7788, 27016 ('$COOP_FW_RULE_NAME')!" -ForegroundColor Green
                }
            } else {
                Write-Host "  [Firewall] Elevated netsh exited with code $($proc.ExitCode)." -ForegroundColor Yellow
            }
        } catch {
            Write-Host "  [Firewall] Elevation cancelled or unavailable ($($_.Exception.Message))." -ForegroundColor Yellow
        }
        return
    }

    # Remove any prior rules with the same exact name so re-running stays idempotent (zero duplicates).
    $null = & netsh advfirewall firewall delete rule name="$COOP_FW_RULE_NAME" 2>$null
    if ($Remove) {
        Write-Host "[Firewall] Removed Windows Firewall rule '$COOP_FW_RULE_NAME'." -ForegroundColor Green
        return
    }

    $null = & netsh advfirewall firewall add rule name="$COOP_FW_RULE_NAME" dir=in action=allow protocol=UDP localport=7788,27016 enable=yes
    $rcIn = $LASTEXITCODE
    $null = & netsh advfirewall firewall add rule name="$COOP_FW_RULE_NAME" dir=out action=allow protocol=UDP localport=7788,27016 enable=yes
    $rcOutLocal = $LASTEXITCODE
    $null = & netsh advfirewall firewall add rule name="$COOP_FW_RULE_NAME" dir=out action=allow protocol=UDP remoteport=7788,27016 enable=yes
    $rcOutRemote = $LASTEXITCODE
    if ($rcIn -ne 0 -or $rcOutLocal -ne 0 -or $rcOutRemote -ne 0) {
        throw "netsh advfirewall failed (in=$rcIn, outLocal=$rcOutLocal, outRemote=$rcOutRemote)"
    }
    Write-Host "[Firewall] Added Inbound & Outbound UDP 7788, 27016 rules '$COOP_FW_RULE_NAME'." -ForegroundColor Green
}

function Show-Banner {
    Write-Host ""
    Write-Host "  ================================================" -ForegroundColor Cyan
    Write-Host "    MENYOO DX12 - Universal DirectX 12 Installer" -ForegroundColor Cyan
    Write-Host "  ================================================" -ForegroundColor Cyan
    Write-Host ""
}

function Pick-FolderDialog([string]$Title) {
    try {
        Add-Type -AssemblyName System.Windows.Forms | Out-Null
        $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
        $dlg.Description = $Title
        $dlg.ShowNewFolderButton = $false
        if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
            return $dlg.SelectedPath
        }
    } catch {}
    return ""
}

function Resolve-Binaries {
    $dll = @(
        "$RepoRoot\dxgi.dll",
        "$RepoRoot\target\release\dxgi.dll"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    $exe = @(
        "$RepoRoot\menyoo-preview.exe",
        "$RepoRoot\target\release\menyoo-preview.exe"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    return @{ Dll = $dll; Exe = $exe }
}

function Ensure-Built {
    param([switch]$RequirePreview)
    $bins = Resolve-Binaries
    if (-not $RequirePreview) {
        if ($bins.Dll -and ($bins.Dll -eq "$RepoRoot\dxgi.dll")) {
            Write-Host "[Ready] Using prebuilt Release dxgi.dll (no Rust required)." -ForegroundColor Green
            return $bins
        }
    } else {
        if ($bins.Exe -and ($bins.Exe -eq "$RepoRoot\menyoo-preview.exe")) {
            Write-Host "[Ready] Using prebuilt menyoo-preview.exe (no Rust required)." -ForegroundColor Green
            return $bins
        }
    }
    if ($SkipBuild) {
        Write-Host "[Build] Skipped (-SkipBuild)." -ForegroundColor Yellow
        return $bins
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        if ($RequirePreview) {
            if ($bins.Exe) {
                Write-Host "[Ready] Using existing menyoo-preview.exe (no Rust required)." -ForegroundColor Green
                return $bins
            }
            Write-Host ""
            Write-Host "  [Info] Standalone Desktop Preview (menyoo-preview.exe) is not present in this folder" -ForegroundColor Yellow
            Write-Host "         (developer-only tool not required to play) and Rust/Cargo is not installed." -ForegroundColor Yellow
            if ($bins.Dll) {
                Write-Host "         Your prebuilt dxgi.dll IS ready right here! Re-run Install-Menyoo.cmd and press [1]" -ForegroundColor Green
                Write-Host "         to install Menyoo DX12 into your DirectX 12 game or runner folder." -ForegroundColor Green
            } else {
                Write-Host "         Download the prebuilt Release .zip from GitHub Releases and press [1] to install." -ForegroundColor Cyan
            }
            Write-Host ""
            return $bins
        }
        if ($bins.Dll) {
            Write-Host "[Ready] Using existing dxgi.dll (no Rust required)." -ForegroundColor Green
            return $bins
        }
        throw "Could not find prebuilt dxgi.dll in '$RepoRoot' and Rust/Cargo is not installed. Did Windows Defender quarantine dxgi.dll, or did you download the GitHub Source Code zip instead of the prebuilt Release .zip (Menyoo-DX12-v3.1.9-Windows-x64.zip)? You can also install Rust 1.88+ from https://rustup.rs/."
    }
    Write-Host "[Build] Building dxgi.dll + menyoo-preview.exe (cargo build --release)..." -ForegroundColor Green
    Push-Location $RepoRoot
    try {
        & cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed (exit $LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
    $bins = Resolve-Binaries
    if (-not $bins.Dll) { throw "Expected dxgi.dll after build." }
    if ($RequirePreview -and (-not $bins.Exe)) { throw "Expected menyoo-preview.exe after build." }
    return $bins
}

function Get-RvaSchemaVersion([string]$Path) {
    if (-not $Path -or (-not (Test-Path -LiteralPath $Path -PathType Leaf))) { return 0 }
    try {
        $j = Get-Content -LiteralPath $Path -Raw -ErrorAction Stop | ConvertFrom-Json
        if ($null -ne $j.schema_version) {
            return [int]$j.schema_version
        }
        return 0
    } catch {
        return 0
    }
}

function Get-PopulatedRvaCount([string]$Path) {
    if (-not $Path -or (-not (Test-Path -LiteralPath $Path))) { return 0 }
    try {
        $j = Get-Content -LiteralPath $Path -Raw -ErrorAction Stop | ConvertFrom-Json
        $n = 0
        foreach ($sec in @("globals", "offsets", "hooks", "functions")) {
            $obj = $j.$sec
            if ($obj) {
                foreach ($p in $obj.PSObject.Properties) {
                    $v = $p.Value
                    if ($null -eq $v) { continue }
                    $s = "$v".Trim()
                    if ($s -and ($s -notmatch '^(0x)?0+$')) {
                        $n++
                    }
                }
            }
        }
        if ($j.builtin_cheat_vehicles) {
            $n += @($j.builtin_cheat_vehicles).Count
        }
        return $n
    } catch {
        return 0
    }
}

function Get-PopulatedNamesCount([string]$Path) {
    if (-not $Path -or (-not (Test-Path -LiteralPath $Path))) { return 0 }
    try {
        $raw = Get-Content -LiteralPath $Path -Raw -Encoding UTF8 -ErrorAction Stop
        if (-not $raw) { return 0 }
        try {
            $j = $raw | ConvertFrom-Json
            $n = 0
            foreach ($sec in @("peds", "vehicles", "weapons", "outfits", "animations", "wardrobe_items", "missions", "stats", "body_morphs", "tattoos", "items", "locations", "vehicle_mod_items")) {
                $obj = $j.$sec
                if ($obj) {
                    if ($obj -is [System.Array]) {
                        foreach ($entry in $obj) {
                            if ($sec -eq "locations") {
                                if ($entry.name -and (([double]$entry.x -ne 0.0) -or ([double]$entry.y -ne 0.0) -or ([double]$entry.z -ne 0.0))) {
                                    $n++
                                }
                                continue
                            }
                            $h = $entry.item_hash
                            if (-not $h) { $h = $entry.expr_hash }
                            if (-not $h) { $h = $entry.dict_hash }
                            if (-not $h) { $h = $entry.script_hash }
                            if (-not $h) { $h = $entry.script_hash32 }
                            if (-not $h) { $h = $entry.hash64 }
                            if (-not $h) { $h = $entry.hash32 }
                            if (-not $h) { $h = $entry.hash }
                            $hs = "$h".Trim()
                            if ($hs -and ($hs -notmatch '^(0x)?0+$')) {
                                $n++
                            }
                        }
                    } else {
                        foreach ($p in $obj.PSObject.Properties) {
                            $k = "$($p.Name)".Trim()
                            if ($k -and ($k -notmatch '^(0x)?0+$')) {
                                $n++
                            }
                        }
                    }
                }
            }
            return $n
        } catch {
            # Fallback for very large names.json files (>2 MB on Windows PowerShell 5.1).
            $m = [regex]::Matches($raw, '"(?:0[xX][0-9a-fA-F]{1,16}|item_hash|dict_hash)"\s*:\s*(?:"0[xX][0-9a-fA-F]{1,16}"|[{"] )?')
            $n = 0
            foreach ($hit in [regex]::Matches($raw, '"0[xX][0-9a-fA-F]{1,16}"')) {
                if ($hit.Value -notmatch '"0[xX]0+"') { $n++ }
            }
            return $n
        }
    } catch {
        return 0
    }
}

function Test-ExeImportsDx12([string]$ExePath) {
    if (-not $ExePath -or (-not (Test-Path -LiteralPath $ExePath -PathType Leaf))) { return $false }
    try {
        $fs = [System.IO.File]::Open($ExePath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
        try {
            $br = New-Object System.IO.BinaryReader($fs)
            if ($fs.Length -lt 256) { return $false }
            if ($br.ReadUInt16() -ne 0x5A4D) { return $false } # 'MZ'
            $fs.Position = 0x3C
            $peOff = [int64]$br.ReadUInt32()
            if ($peOff -lt 64 -or ($peOff + 264) -gt $fs.Length) { return $false }
            $fs.Position = $peOff
            if ($br.ReadUInt32() -ne 0x00004550) { return $false } # 'PE\0\0'
            $null = $br.ReadUInt16() # Machine
            $numSec = $br.ReadUInt16()
            $fs.Position = $peOff + 20
            $optSize = $br.ReadUInt16()
            $fs.Position = $peOff + 24
            $magic = $br.ReadUInt16()
            $impDirOff   = if ($magic -eq 0x020B) { $peOff + 24 + 120 } elseif ($magic -eq 0x010B) { $peOff + 24 + 104 } else { return $false }
            $delayDirOff = if ($magic -eq 0x020B) { $peOff + 24 + 216 } elseif ($magic -eq 0x010B) { $peOff + 24 + 200 } else { return $false }
            $fs.Position = $impDirOff
            $impRva = $br.ReadUInt32()
            $null = $br.ReadUInt32()
            $fs.Position = $delayDirOff
            $delayRva = $br.ReadUInt32()
            $null = $br.ReadUInt32()
            if (($impRva -eq 0 -and $delayRva -eq 0) -or $numSec -eq 0 -or $numSec -gt 96) { return $false }

            $secTableOff = $peOff + 24 + $optSize
            $secs = New-Object System.Collections.ArrayList
            for ($i = 0; $i -lt $numSec; $i++) {
                $sOff = $secTableOff + ($i * 40)
                if (($sOff + 40) -gt $fs.Length) { break }
                $fs.Position = $sOff + 8
                $vSize = [uint64]$br.ReadUInt32()
                $vAddr = [uint64]$br.ReadUInt32()
                $rSize = [uint64]$br.ReadUInt32()
                $rPtr  = [uint64]$br.ReadUInt32()
                $span = if ($vSize -gt $rSize) { $vSize } else { $rSize }
                [void]$secs.Add(@{ VA = $vAddr; End = ($vAddr + $span); Raw = $rPtr })
            }

            $rvaToOff = {
                param([uint64]$rva)
                foreach ($s in $secs) {
                    if ($rva -ge $s.VA -and $rva -lt $s.End) {
                        return [int64]($s.Raw + ($rva - $s.VA))
                    }
                }
                return [int64]-1
            }

            $readAsciiAtRva = {
                param([uint64]$rva)
                $nameOff = & $rvaToOff $rva
                if ($nameOff -lt 0 -or $nameOff -ge $fs.Length) { return "" }
                $fs.Position = $nameOff
                $buf = $br.ReadBytes(64)
                if ($null -eq $buf -or $buf.Length -eq 0) { return "" }
                $z = [Array]::IndexOf($buf, [byte]0)
                $len = if ($z -ge 0) { $z } else { $buf.Length }
                if ($len -le 0) { return "" }
                return [System.Text.Encoding]::ASCII.GetString($buf, 0, $len).ToLowerInvariant()
            }

            # 1. Check standard PE Import Directory (#1)
            if ($impRva -ne 0) {
                $descOff = & $rvaToOff ([uint64]$impRva)
                if ($descOff -ge 0) {
                    for ($idx = 0; $idx -lt 512; $idx++) {
                        $cur = $descOff + ($idx * 20)
                        if (($cur + 20) -gt $fs.Length) { break }
                        $fs.Position = $cur
                        $oft = $br.ReadUInt32()
                        $null = $br.ReadUInt32()
                        $null = $br.ReadUInt32()
                        $nameRva = $br.ReadUInt32()
                        $ft = $br.ReadUInt32()
                        if ($oft -eq 0 -and $nameRva -eq 0 -and $ft -eq 0) { break }
                        if ($nameRva -eq 0) { continue }
                        $dllName = & $readAsciiAtRva ([uint64]$nameRva)
                        if ($dllName -eq "d3d12.dll" -or $dllName -eq "dxgi.dll") {
                            return $true
                        }
                    }
                }
            }

            # 2. Check PE Delay-Load Import Directory (#13)
            if ($delayRva -ne 0) {
                $dOff = & $rvaToOff ([uint64]$delayRva)
                if ($dOff -ge 0) {
                    for ($idx = 0; $idx -lt 256; $idx++) {
                        $cur = $dOff + ($idx * 32)
                        if (($cur + 32) -gt $fs.Length) { break }
                        $fs.Position = $cur
                        $attrs = $br.ReadUInt32()
                        $nameRva = $br.ReadUInt32()
                        if ($attrs -eq 0 -and $nameRva -eq 0) { break }
                        if ($nameRva -eq 0 -or (($attrs -band 1) -eq 0)) { continue }
                        $dllName = & $readAsciiAtRva ([uint64]$nameRva)
                        if ($dllName -eq "d3d12.dll" -or $dllName -eq "dxgi.dll") {
                            return $true
                        }
                    }
                }
            }
            return $false
        } finally {
            $fs.Dispose()
        }
    } catch {
        return $false
    }
}

function Find-CompanionDx12EngineDirs([string]$PickedDir) {
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    $found = New-Object System.Collections.ArrayList

    $checkDir = {
        param([string]$CandDir)
        if (-not $CandDir -or (-not (Test-Path -LiteralPath $CandDir -PathType Container))) { return }
        try { $norm = (Resolve-Path -LiteralPath $CandDir).Path } catch { return }
        if ($norm.Equals($PickedDir, [System.StringComparison]::OrdinalIgnoreCase)) { return }
        if ($norm.Equals($RepoRoot, [System.StringComparison]::OrdinalIgnoreCase)) { return }
        if ($seen.Contains($norm)) { return }
        $dxExes = @(Get-ChildItem -LiteralPath $norm -Filter "*.exe" -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -notmatch '^(menyoo-preview|unins|setup|vc_redist|dxsetup|crashpad|updater|elevat|helper)' } |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 8 |
            Where-Object { Test-ExeImportsDx12 $_.FullName })
        if ($dxExes.Count -gt 0) {
            [void]$seen.Add($norm)
            $shown = @($dxExes | Select-Object -First 3 | ForEach-Object { $_.Name })
            if ($dxExes.Count -gt 3) { $shown += "+$($dxExes.Count - 3) more" }
            [void]$found.Add([PSCustomObject]@{
                Dir  = $norm
                Exes = $shown
            })
        }
    }

    $scanRootForEngine = {
        param([string]$Root)
        if (-not $Root -or (-not (Test-Path -LiteralPath $Root -PathType Container))) { return }
        foreach ($sub in @("", "bin", "bin\x64", "engine", "Binaries\Win64", "app", "runtime", "probes", "target\release", "target\diagfast", "target\diag")) {
            $d = if ($sub) { Join-Path $Root $sub } else { $Root }
            & $checkDir $d
        }
        $targetDir = Join-Path $Root "target"
        if (Test-Path -LiteralPath $targetDir -PathType Container) {
            foreach ($proj in @(Get-ChildItem -LiteralPath $targetDir -Directory -ErrorAction SilentlyContinue)) {
                & $checkDir $proj.FullName
                foreach ($prof in @("release", "diagfast", "diag", "debug")) {
                    & $checkDir (Join-Path $proj.FullName $prof)
                }
            }
        }
    }

    # 1. Check standard nested engine/build subfolders inside the picked directory (e.g. .\bin\*.exe).
    & $scanRootForEngine $PickedDir

    # 1b. If user picked a parent folder one level higher (e.g. Downloads\ or Games\), scan recently modified
    #     subfolders + their \bin and \engine directories (sorted newest-first so newly unpacked runners match fast!).
    if ($found.Count -eq 0) {
        $childDirs = @(Get-ChildItem -LiteralPath $PickedDir -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -notmatch '^(\.|menyooStuff|cache|logs|data|saves|screenshots|__pycache__|node_modules|Windows|Program Files)' } |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 35)
        foreach ($cd in $childDirs) {
            & $checkDir $cd.FullName
            foreach ($sub in @("bin", "bin\x64", "engine", "Binaries\Win64")) {
                & $checkDir (Join-Path $cd.FullName $sub)
            }
        }
    }

    # 2. Check .bat/.cmd launcher scripts in the picked directory for relative/absolute .exe targets.
    foreach ($bat in @(Get-ChildItem -LiteralPath $PickedDir -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -ieq ".bat" -or $_.Extension -ieq ".cmd" })) {
        if ($bat.Name -match '^(Install|Uninstall)-Menyoo\.cmd$') { continue }
        $txt = Get-Content -LiteralPath $bat.FullName -Raw -ErrorAction SilentlyContinue
        if (-not $txt) { continue }
        $matches = [regex]::Matches($txt, '(?i)([A-Za-z]:\\[^"''\r\n<>|]+\.exe|[A-Za-z0-9_.\-\\]+\\[^"''\r\n<>|\s]+\.exe)')
        foreach ($m in $matches) {
            $raw = $m.Groups[1].Value.Trim()
            $candExe = if ([System.IO.Path]::IsPathRooted($raw)) { $raw } else { Join-Path $PickedDir $raw }
            if (Test-Path -LiteralPath $candExe -PathType Leaf) {
                & $checkDir (Split-Path -Parent $candExe)
            }
        }
    }

    # 3. Collect launcher stems from .exe files and .lnk shortcuts in the picked directory
    #    and inspect standard AppData companion engine/build directories.
    $stems = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($exe in @(Get-ChildItem -LiteralPath $PickedDir -Filter "*.exe" -File -ErrorAction SilentlyContinue)) {
        $stem = [System.IO.Path]::GetFileNameWithoutExtension($exe.Name)
        if ($stem -and $stem -notmatch '^menyoo') { [void]$stems.Add($stem) }
    }
    $lnks = @(Get-ChildItem -LiteralPath $PickedDir -Filter "*.lnk" -File -ErrorAction SilentlyContinue)
    if ($lnks.Count -gt 0) {
        try {
            $wsh = New-Object -ComObject WScript.Shell
            foreach ($lnk in $lnks) {
                $sName = [System.IO.Path]::GetFileNameWithoutExtension($lnk.Name)
                if ($sName) { [void]$stems.Add($sName) }
                try {
                    $sc = $wsh.CreateShortcut($lnk.FullName)
                    if ($sc.TargetPath -and (Test-Path -LiteralPath $sc.TargetPath -PathType Leaf)) {
                        $tStem = [System.IO.Path]::GetFileNameWithoutExtension($sc.TargetPath)
                        if ($tStem) { [void]$stems.Add($tStem) }
                        & $scanRootForEngine (Split-Path -Parent $sc.TargetPath)
                    }
                } catch {}
            }
        } catch {}
    }

    foreach ($stem in $stems) {
        if ($env:LOCALAPPDATA) {
            & $scanRootForEngine (Join-Path $env:LOCALAPPDATA $stem)
        }
        if ($env:APPDATA) {
            $cfgDir = Join-Path $env:APPDATA $stem
            foreach ($cfgName in @("config.json", "settings.json")) {
                $cfgFile = Join-Path $cfgDir $cfgName
                if (Test-Path -LiteralPath $cfgFile -PathType Leaf) {
                    try {
                        $cj = Get-Content -LiteralPath $cfgFile -Raw | ConvertFrom-Json
                        foreach ($prop in @("installDir", "install_dir", "workspace", "engineDir", "engine_dir")) {
                            $pv = $cj.$prop
                            if ($pv -is [string] -and $pv.Trim() -and (Test-Path -LiteralPath $pv.Trim() -PathType Container)) {
                                & $scanRootForEngine $pv.Trim()
                            }
                        }
                    } catch {}
                }
            }
        }
    }

    return @($found)
}

function Test-IsMenyooProxyDll([string]$DllPath) {
    if (-not $DllPath -or (-not (Test-Path -LiteralPath $DllPath -PathType Leaf))) { return $false }
    try {
        $fi = Get-Item -LiteralPath $DllPath -ErrorAction Stop
        if ($fi.Length -gt 20MB -or $fi.Length -lt 4KB) { return $false }
        $bytes = [System.IO.File]::ReadAllBytes($DllPath)
        $txt = [System.Text.Encoding]::ASCII.GetString($bytes)
        return ($txt.IndexOf("MenyooDX12ProxyMarker", [System.StringComparison]::Ordinal) -ge 0) -or
               ($txt.IndexOf("menyoo_proxy.log", [System.StringComparison]::Ordinal) -ge 0)
    } catch {
        return $false
    }
}

function Get-LanguagePackStringCount([string]$Path) {
    if (-not $Path -or (-not (Test-Path -LiteralPath $Path -PathType Leaf))) { return -1 }
    try {
        $j = Get-Content -LiteralPath $Path -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
        if ($j -and $j.strings) {
            return @($j.strings.PSObject.Properties).Count
        }
        return 0
    } catch {
        return -1
    }
}

function Stage-StuffDir([string]$TargetStuff) {
    $folders = @(
        $TargetStuff,
        "$TargetStuff\Outfits",
        "$TargetStuff\Vehicles",
        "$TargetStuff\Spooner",
        "$TargetStuff\Maps",
        "$TargetStuff\Sounds",
        "$TargetStuff\Fonts",
        "$TargetStuff\Previews",
        "$TargetStuff\Captures",
        "$TargetStuff\plugins",
        "$TargetStuff\languages",
        "$TargetStuff\scripts"
    )
    foreach ($f in $folders) {
        if (-not (Test-Path -LiteralPath $f)) {
            New-Item -ItemType Directory -Path $f -Force | Out-Null
        }
    }

    $pluginsReadmeSrc = "$RepoRoot\menyooStuff\plugins\README.txt"
    $pluginsReadmeDst = "$TargetStuff\plugins\README.txt"
    if (Test-Path -LiteralPath $pluginsReadmeSrc -PathType Leaf) {
        Copy-Item -LiteralPath $pluginsReadmeSrc -Destination $pluginsReadmeDst -Force
    } elseif (-not (Test-Path -LiteralPath $pluginsReadmeDst -PathType Leaf)) {
        @'
MENYOO DX12 - Plugins & Scripts Quick-Start Guide (menyooStuff\plugins\)
========================================================================

OPTION A: ZERO-COMPILE .ms SCRIPTS (30 Seconds -- Notepad Only!)
- Create `menyooStuff\scripts\my_script.ms` in Notepad (see `demo_stunt_boost.ms`),
  press Ctrl + F7 in-game to hot-reload, and run from Main Menu -> Scripts & Macros.

OPTION B: NATIVE 64-BIT .dll PLUGINS (Rust or C/C++, SDK v2)
- Drop compiled 64-bit Windows plugin DLLs (*.dll) directly into this folder.
- Menyoo DX12 loads every *.dll here on startup (when [plugins] enabled = true
  in menyooStuff\menyooConfig.ini) and exposes their submenus under Main Menu -> Plugins.
- Use Main Menu -> Plugins -> Reload Plugins to hot-reload updated DLLs live,
  or Unload All Plugins to unload them cleanly. Diagnostics go to menyooStuff\plugins.log.
- When this folder contains zero *.dll files, the plugin runtime adds 0.00 ms overhead.
- Build the Rust SDK v2 template (`crates/menyoo-plugin-sdk` + `examples/hello-plugin`
  in https://github.com/joeplenty/menyoo-dx12):
    cargo build --release -p hello-plugin
  Then copy `target\release\hello_plugin.dll` into `menyooStuff\plugins\`.
- Only load plugin DLLs from authors you trust -- native DLLs run in-process.
'@ | Set-Content -LiteralPath $pluginsReadmeDst -Encoding ASCII
    }

    $srcLanguages = @(
        "$RepoRoot\menyooStuff\languages",
        "$RepoRoot\config\languages"
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Container } | Select-Object -First 1
    if ($srcLanguages) {
        $langInstalled = 0
        foreach ($lf in @(Get-ChildItem -LiteralPath $srcLanguages -File -ErrorAction SilentlyContinue)) {
            $dstLang = Join-Path "$TargetStuff\languages" $lf.Name
            if ($lf.Name -ieq "README.txt" -or (-not (Test-Path -LiteralPath $dstLang -PathType Leaf))) {
                Copy-Item -LiteralPath $lf.FullName -Destination $dstLang -Force
                if ($lf.Extension -ieq ".json") { $langInstalled++ }
            } elseif ($lf.Extension -ieq ".json") {
                # Upgrade starter language pack whenever bundled string count exceeds installed count
                # (avoids false skips when LF vs CRLF line endings make an older file slightly larger in bytes).
                $srcCount = Get-LanguagePackStringCount $lf.FullName
                $dstCount = Get-LanguagePackStringCount $dstLang
                $shouldUpgrade = if ($srcCount -ge 0 -and $dstCount -ge 0) {
                    $srcCount -gt $dstCount
                } else {
                    $lf.Length -gt (Get-Item -LiteralPath $dstLang).Length
                }
                if ($shouldUpgrade) {
                    Copy-Item -LiteralPath $lf.FullName -Destination $dstLang -Force
                    $langInstalled++
                }
            }
        }
        if ($langInstalled -gt 0) {
            Write-Host "[i18n] Installed/updated $langInstalled language pack(s) in $TargetStuff\languages" -ForegroundColor Green
        }
    }

    $srcScripts = @(
        "$RepoRoot\menyooStuff\scripts",
        "$RepoRoot\config\scripts"
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Container } | Select-Object -First 1
    if ($srcScripts) {
        foreach ($sf in @(Get-ChildItem -LiteralPath $srcScripts -File -ErrorAction SilentlyContinue)) {
            $dstScript = Join-Path "$TargetStuff\scripts" $sf.Name
            if ($sf.Name -ieq "README.txt" -or (-not (Test-Path -LiteralPath $dstScript -PathType Leaf))) {
                Copy-Item -LiteralPath $sf.FullName -Destination $dstScript -Force
            }
        }
    }

    $srcPreviews = @(
        "$RepoRoot\menyooStuff\Previews",
        "$RepoRoot\assets\Previews"
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Container } | Select-Object -First 1
    if ($srcPreviews) {
        Copy-TreeLiteral $srcPreviews "$TargetStuff\Previews"
    }

    $srcCfg = @(
        "$RepoRoot\config\menyooConfig.example.ini",
        "$RepoRoot\menyooStuff\menyooConfig.ini"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    $cfgDst = "$TargetStuff\menyooConfig.ini"
    if ($srcCfg -and (-not (Test-Path -LiteralPath $cfgDst))) {
        Copy-Item -LiteralPath $srcCfg -Destination $cfgDst -Force
        Write-Host "[Config] Created default config: $cfgDst" -ForegroundColor Green
    } else {
        Write-Host "[Config] Preserved existing config: $cfgDst" -ForegroundColor Yellow
    }

    $exampleRvasPath = "$RepoRoot\config\rvas.example.json"
    $expectedSchema = 0
    if (Test-Path -LiteralPath $exampleRvasPath) {
        Copy-Item -LiteralPath $exampleRvasPath -Destination "$TargetStuff\rvas.example.json" -Force
        $expectedSchema = Get-RvaSchemaVersion $exampleRvasPath
    }
    $bundledRvas = @(
        "$RepoRoot\menyooStuff\rvas.json",
        "$RepoRoot\config\rvas.json"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    $rvasDst = "$TargetStuff\rvas.json"
    if ($bundledRvas) {
        $bundledCount  = Get-PopulatedRvaCount $bundledRvas
        $bundledSchema = Get-RvaSchemaVersion $bundledRvas
        $needInstallRvas = -not (Test-Path -LiteralPath $rvasDst)
        $isUpgrade = $false
        $existingCount = 0
        $existingSchema = 0
        if (-not $needInstallRvas) {
            $existingTxt    = Get-Content -LiteralPath $rvasDst -Raw -ErrorAction SilentlyContinue
            $existingCount  = Get-PopulatedRvaCount $rvasDst
            $existingSchema = Get-RvaSchemaVersion $rvasDst
            if (-not $existingTxt -or ($existingTxt -match '"main_tick_callsite"\s*:\s*"?0x0+"?(?=[,\s\}])') -or $existingCount -eq 0) {
                $needInstallRvas = $true
                Write-Host "[Schema] Replacing empty template rvas.json with working Release rvas.json..." -ForegroundColor Yellow
            } elseif (($bundledSchema -gt $existingSchema) -or ($bundledCount -gt $existingCount)) {
                $needInstallRvas = $true
                $isUpgrade = $true
                Copy-Item -LiteralPath $rvasDst -Destination "$rvasDst.bak" -Force
            }
        }
        if ($needInstallRvas) {
            Copy-Item -LiteralPath $bundledRvas -Destination $rvasDst -Force
            if ($isUpgrade) {
                Write-Host "[Schema] Upgraded rvas.json (Schema v$existingSchema -> v$bundledSchema, $existingCount -> $bundledCount entries; previous saved to rvas.json.bak)" -ForegroundColor Green
            } else {
                Write-Host "[Schema] Installed ready-to-use rvas.json (Schema v$bundledSchema, $bundledCount entries): $rvasDst" -ForegroundColor Green
            }
        } else {
            Write-Host "[Schema] Verified existing rvas.json is up-to-date (Schema v$existingSchema, $existingCount entries): $rvasDst" -ForegroundColor Green
        }
    }
    if ((Test-Path -LiteralPath $rvasDst -PathType Leaf) -and $expectedSchema -gt 0) {
        $finalSchema = Get-RvaSchemaVersion $rvasDst
        if ($finalSchema -gt 0 -and $finalSchema -lt $expectedSchema) {
            if ($bundledRvas) {
                Write-Host "[Schema] WARNING: $rvasDst is Schema v$finalSchema, but this build expects Schema v$expectedSchema!" -ForegroundColor Yellow
                Write-Host "         Update rvas.json from the latest Release package so all features work properly." -ForegroundColor Yellow
            } else {
                Write-Host "[Schema] Built-in embedded defaults (Schema v$expectedSchema) are compiled inside dxgi.dll;" -ForegroundColor Cyan
                Write-Host "         existing older $rvasDst (v$finalSchema) kept as optional override (delete it to use pure embedded defaults)." -ForegroundColor Cyan
            }
        }
    }

    if (Test-Path -LiteralPath "$RepoRoot\config\names.example.json") {
        Copy-Item -LiteralPath "$RepoRoot\config\names.example.json" -Destination "$TargetStuff\names.example.json" -Force
    }
    $bundledNames = @(
        "$RepoRoot\menyooStuff\names.json",
        "$RepoRoot\config\names.json"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    $namesDst = "$TargetStuff\names.json"
    if ($bundledNames) {
        $bundledNamesCount = Get-PopulatedNamesCount $bundledNames
        $needInstallNames = -not (Test-Path -LiteralPath $namesDst)
        $isNamesUpgrade = $false
        $existingNamesCount = 0
        if (-not $needInstallNames) {
            $existingNamesCount = Get-PopulatedNamesCount $namesDst
            if ($existingNamesCount -eq 0 -and $bundledNamesCount -gt 0) {
                $needInstallNames = $true
                Write-Host "[Names] Replacing empty template names.json with Release names.json..." -ForegroundColor Yellow
            } elseif ($bundledNamesCount -gt $existingNamesCount) {
                $needInstallNames = $true
                $isNamesUpgrade = $true
                Copy-Item -LiteralPath $namesDst -Destination "$namesDst.bak" -Force
            }
        }
        if ($needInstallNames) {
            Copy-Item -LiteralPath $bundledNames -Destination $namesDst -Force
            if ($isNamesUpgrade) {
                Write-Host "[Names] Upgraded names.json ($existingNamesCount -> $bundledNamesCount entries; previous saved to names.json.bak)" -ForegroundColor Green
            } else {
                Write-Host "[Names] Installed ready-to-use names.json ($bundledNamesCount entries): $namesDst" -ForegroundColor Green
            }
        } else {
            Write-Host "[Names] Preserved existing up-to-date names.json ($existingNamesCount entries): $namesDst" -ForegroundColor Yellow
        }
    }
}

function Find-ConflictingDxgiManager([string]$TargetDir) {
    if (-not $TargetDir -or (-not (Test-Path -LiteralPath $TargetDir -PathType Container))) { return $null }
    $uwDll = Join-Path $TargetDir "ultrawide\dxgi.dll"
    $hasUwDll = Test-Path -LiteralPath $uwDll -PathType Leaf
    $conflictScripts = New-Object System.Collections.ArrayList

    $scanDirs = @($TargetDir)
    if ((Split-Path -Leaf $TargetDir) -ieq "bin") {
        $parent = Split-Path -Parent $TargetDir
        if ($parent -and (Test-Path -LiteralPath $parent -PathType Container)) {
            $scanDirs += $parent
        }
    }
    foreach ($sd in $scanDirs) {
        foreach ($f in @(Get-ChildItem -LiteralPath $sd -File -ErrorAction SilentlyContinue | Where-Object {
            ($_.Extension -ieq ".ps1" -or $_.Extension -ieq ".cmd" -or $_.Extension -ieq ".bat") -and
            ($_.Name -notmatch '^(Install|Uninstall)-Menyoo\.(cmd|ps1)$')
        } | Select-Object -First 20)) {
            try {
                if ($f.Length -gt 512KB) { continue }
                $txt = Get-Content -LiteralPath $f.FullName -Raw -ErrorAction SilentlyContinue
                if (-not $txt) { continue }
                if (($txt -match '(?i)ultrawide[/\\]dxgi\.dll') -or
                    (($txt -match '(?i)dxgi\.dll') -and ($txt -match '(?i)(Remove-Item|Copy-Item|\bdel\b|\berase\b|\bmove\b)') -and ($txt -match '(?i)ultrawide'))) {
                    [void]$conflictScripts.Add($f.FullName)
                }
            } catch {}
        }
    }

    if (-not $hasUwDll -and $conflictScripts.Count -eq 0) { return $null }
    return [PSCustomObject]@{
        UltrawideDll    = $uwDll
        HasUltrawideDll = $hasUwDll
        ConflictScripts = @($conflictScripts)
    }
}

function Resolve-ConflictingUltrawideDxgi([string]$TargetDir, [string]$StuffDir, [bool]$AllowPrompt) {
    $info = Find-ConflictingDxgiManager $TargetDir
    if ($null -eq $info -or (-not $info.HasUltrawideDll)) { return }

    $uwDll      = $info.UltrawideDll
    $uwDisabled = "$uwDll.disabled"
    $chainDst   = Join-Path $TargetDir "dxgi_chain.dll"
    $chainMark  = Join-Path $StuffDir ".menyoo_chained_from_ultrawide"

    Write-Host ""
    Write-Host "  [!] CONFLICTING companion 'ultrawide\dxgi.dll' DETECTED!" -ForegroundColor Yellow
    if ($info.ConflictScripts.Count -gt 0) {
        $names = @($info.ConflictScripts | ForEach-Object { Split-Path -Leaf $_ }) -join ", "
        Write-Host "      Local launcher script(s) ($names) delete or overwrite dxgi.dll on every launch" -ForegroundColor Yellow
    } else {
        Write-Host "      Many launcher scripts delete or overwrite dxgi.dll on every launch" -ForegroundColor Yellow
    }
    Write-Host "      whenever 'ultrawide\dxgi.dll' is present -- which silently prevents Menyoo from loading!" -ForegroundColor Yellow
    Write-Host ""

    if ($AllowPrompt) {
        Write-Host "      Choose how to resolve this conflict:" -ForegroundColor Cyan
        Write-Host "        [1] Chain both mods (Recommended -- moves ultrawide\dxgi.dll -> dxgi_chain.dll" -ForegroundColor Green
        Write-Host "            so Menyoo chains it AND the launcher stops deleting dxgi.dll)" -ForegroundColor Green
        Write-Host "        [2] Disable ultrawide\dxgi.dll (renames to ultrawide\dxgi.dll.disabled" -ForegroundColor White
        Write-Host "            so the launcher stops deleting Menyoo's dxgi.dll)" -ForegroundColor White
        Write-Host "        [3] Skip (keep as-is -- launcher may delete/overwrite dxgi.dll on launch)" -ForegroundColor DarkGray
        Write-Host ""
        $ans = (Read-Host "  Press Enter for [1], or enter 1, 2, or 3").Trim()
        if (-not $ans -or $ans -eq "1") {
            if ((Test-Path -LiteralPath $chainDst -PathType Leaf) -and (-not (Test-IsMenyooProxyDll $chainDst))) {
                # Never overwrite an already-chained third-party dxgi_chain.dll (e.g. Streamline/ReShade/OptiScaler)
                # into an unloaded .bak; disable ultrawide\dxgi.dll cleanly so both primary chain & Menyoo survive!
                Move-Item -LiteralPath $uwDll -Destination $uwDisabled -Force
                Write-Host "  [Keep Chain] Preserved existing third-party $chainDst intact (not overwritten!)." -ForegroundColor Green
                Write-Host "  [Disabled]   Renamed ultrawide\dxgi.dll -> ultrawide\dxgi.dll.disabled to stop launcher overwrite (restored on uninstall)." -ForegroundColor Yellow
            } else {
                Move-Item -LiteralPath $uwDll -Destination $chainDst -Force
                Set-Content -LiteralPath $chainMark -Value "ultrawide\dxgi.dll" -Encoding ASCII
                Write-Host "  [Chain] Moved ultrawide\dxgi.dll -> $chainDst (Menyoo will auto-chain it; restored on uninstall)." -ForegroundColor Green
            }
        } elseif ($ans -eq "2") {
            Move-Item -LiteralPath $uwDll -Destination $uwDisabled -Force
            Write-Host "  [Disabled] Renamed ultrawide\dxgi.dll -> ultrawide\dxgi.dll.disabled (restored on uninstall)." -ForegroundColor Green
        } else {
            Write-Host "  [Skipped] Left ultrawide\dxgi.dll untouched. If F7 does not load, re-run installer and pick [1] or [2]." -ForegroundColor Yellow
        }
    } else {
        Write-Host "      Unattended mode (-GameDir): left 'ultrawide\dxgi.dll' untouched." -ForegroundColor Yellow
        Write-Host "      To prevent the launcher from deleting Menyoo's dxgi.dll on launch, pick one:" -ForegroundColor White
        Write-Host "        Option 1 (Chain both): Move-Item `"$uwDll`" `"$chainDst`"" -ForegroundColor Cyan
        Write-Host "        Option 2 (Disable UW): Rename-Item `"$uwDll`" `"dxgi.dll.disabled`"" -ForegroundColor Cyan
    }
    Write-Host ""
}

function Get-LauncherMenuPs1Candidates([string]$TargetDir) {
    $out = New-Object System.Collections.Generic.List[string]
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    if (-not $TargetDir -or (-not (Test-Path -LiteralPath $TargetDir -PathType Container))) { return @() }
    $dirs = @($TargetDir)
    $leaf = Split-Path -Leaf $TargetDir
    if ($leaf -match '^(bin|engine|app|runtime|x64)$') {
        $parent = Split-Path -Parent $TargetDir
        if ($parent -and (Test-Path -LiteralPath $parent -PathType Container)) {
            $dirs += $parent
        }
    }
    foreach ($d in $dirs) {
        $cand = Join-Path $d "menu.ps1"
        if (Test-Path -LiteralPath $cand -PathType Leaf) {
            try { $norm = (Resolve-Path -LiteralPath $cand).Path } catch { $norm = $cand }
            if ($seen.Add($norm)) { $out.Add($norm) }
        }
    }
    return @($out)
}

function Protect-LauncherMenuPs1Dxgi([string]$TargetDir, [string]$StuffDir) {
    $candidates = @(Get-LauncherMenuPs1Candidates $TargetDir)
    if ($candidates.Count -eq 0) { return }

    $markerPath = Join-Path $StuffDir ".menyoo_patched_menu_ps1"
    $recorded = New-Object System.Collections.Generic.List[string]
    $recSeen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    if (Test-Path -LiteralPath $markerPath -PathType Leaf) {
        foreach ($ln in @(Get-Content -LiteralPath $markerPath -ErrorAction SilentlyContinue)) {
            $t = "$ln".Trim()
            if ($t -and $recSeen.Add($t)) { $recorded.Add($t) }
        }
    }

    foreach ($menuPath in $candidates) {
        try {
            $fi = Get-Item -LiteralPath $menuPath -Force -ErrorAction Stop
            if ($fi.Length -le 0 -or $fi.Length -gt 1MB) { continue }
            $raw = [System.IO.File]::ReadAllText($menuPath, [System.Text.Encoding]::UTF8)
            if (-not $raw) { continue }

            $tokens = $null
            $parseErrors = $null
            $ast = [System.Management.Automation.Language.Parser]::ParseInput($raw, [ref]$tokens, [ref]$parseErrors)
            if ($null -eq $ast -or ($parseErrors -and $parseErrors.Count -gt 0)) { continue }

            # Collect any variable names assigned a path ending in dxgi.dll (excluding dxgi.dll.bak / dxgi_chain.dll).
            $dxgiVars = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
            foreach ($assign in @($ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.AssignmentStatementAst] }, $true))) {
                $rhsText = $assign.Right.Extent.Text
                if ($rhsText -match '(?i)dxgi\.dll(?![.\w])') {
                    if ($assign.Left -is [System.Management.Automation.Language.VariableExpressionAst]) {
                        [void]$dxgiVars.Add($assign.Left.VariablePath.UserPath)
                    }
                }
            }

            $targetsDxgi = {
                param([string]$text)
                if ($text -match '(?i)dxgi\.dll(?![.\w])') { return $true }
                foreach ($vn in $dxgiVars) {
                    if ($text -match ('(?i)\$' + [regex]::Escape($vn) + '\b')) { return $true }
                }
                return $false
            }

            # Find every command or [System.IO.File]::Delete(...) call that deletes dxgi.dll.
            $hits = New-Object System.Collections.ArrayList
            foreach ($cmd in @($ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] }, $true))) {
                $cmdName = $cmd.GetCommandName()
                if ($cmdName -and ($cmdName -match '^(?i)(Remove-Item|Microsoft\.PowerShell\.Management\\Remove-Item|ri|del|rm|erase)$')) {
                    if (& $targetsDxgi $cmd.Extent.Text) {
                        [void]$hits.Add($cmd.Extent)
                    }
                }
            }
            foreach ($inv in @($ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.InvokeMemberExpressionAst] }, $true))) {
                $memName = if ($inv.Member) { $inv.Member.Extent.Text } else { "" }
                if ($memName -ieq "Delete" -and ($inv.Expression.Extent.Text -match '(?i)(System\.IO\.File|IO\.File|File)')) {
                    if (& $targetsDxgi $inv.Extent.Text) {
                        [void]$hits.Add($inv.Extent)
                    }
                }
            }

            if ($hits.Count -eq 0) {
                if (($raw -match '\[Menyoo DX12\]') -and (Test-Path -LiteralPath "$menuPath.menyoo.bak" -PathType Leaf)) {
                    if ($recSeen.Add($menuPath)) { $recorded.Add($menuPath) }
                    Write-Host "[Launcher] $menuPath is already guarded to preserve Menyoo dxgi.dll." -ForegroundColor Green
                }
                continue
            }

            # Deduplicate overlapping extents (keep outermost) and sort descending by StartOffset.
            $ordered = @($hits | Sort-Object @{ Expression = { $_.StartOffset }; Descending = $false }, @{ Expression = { $_.EndOffset }; Descending = $true })
            $nonOverlap = New-Object System.Collections.ArrayList
            $lastEnd = -1
            foreach ($ext in $ordered) {
                if ($ext.StartOffset -ge $lastEnd) {
                    [void]$nonOverlap.Add($ext)
                    $lastEnd = $ext.EndOffset
                }
            }
            $edits = @($nonOverlap | Sort-Object @{ Expression = { $_.StartOffset }; Descending = $true })

            $nl = if ($raw.Contains("`r`n")) { "`r`n" } else { "`n" }
            $patched = $raw
            foreach ($ext in $edits) {
                $sOff = $ext.StartOffset
                $eOff = $ext.EndOffset
                $stmtText = $patched.Substring($sOff, $eOff - $sOff)

                # Determine whether this delete command is standalone on its own line(s).
                $lineStart = $patched.LastIndexOf("`n", [Math]::Max(0, $sOff - 1))
                $lineStart = if ($lineStart -lt 0) { 0 } else { $lineStart + 1 }
                $beforeOnLine = $patched.Substring($lineStart, $sOff - $lineStart)

                $nextNl = $patched.IndexOf("`n", $eOff)
                $lineEnd = if ($nextNl -lt 0) { $patched.Length } else { $nextNl }
                $afterOnLine = $patched.Substring($eOff, $lineEnd - $eOff).TrimEnd("`r")

                if (($beforeOnLine -match '^[ \t]*$') -and ($afterOnLine -match '^[ \t]*(?:#.*)?$')) {
                    $indent = $beforeOnLine
                    $commentedLines = @($stmtText -split "`r?`n" | ForEach-Object {
                        if ($_.Length -gt 0) { "# $_" } else { "#" }
                    })
                    $replacement = "# [Menyoo DX12] Preserved dxgi.dll (restored on uninstall):$nl$indent" + ($commentedLines -join "$nl$indent")
                    $patched = $patched.Substring(0, $sOff) + $replacement + $patched.Substring($eOff)
                } else {
                    $replacement = '$null <# [Menyoo DX12] Preserved dxgi.dll #>'
                    $patched = $patched.Substring(0, $sOff) + $replacement + $patched.Substring($eOff)
                }
            }

            # Syntax-verify patched script via PowerShell AST parser BEFORE touching disk!
            $t2 = $null
            $e2 = $null
            [void][System.Management.Automation.Language.Parser]::ParseInput($patched, [ref]$t2, [ref]$e2)
            if ($e2 -and $e2.Count -gt 0) {
                Write-Host "[Launcher] WARNING: Skipped auto-guarding $menuPath (patched AST check reported $($e2.Count) error(s)); original left untouched." -ForegroundColor Yellow
                continue
            }

            $bakPath = "$menuPath.menyoo.bak"
            if (-not (Test-Path -LiteralPath $bakPath -PathType Leaf)) {
                Copy-Item -LiteralPath $menuPath -Destination $bakPath -Force
            }
            if ($fi.IsReadOnly) { $fi.IsReadOnly = $false }
            [System.IO.File]::WriteAllText($menuPath, $patched, (New-Object System.Text.UTF8Encoding($false)))
            if ($recSeen.Add($menuPath)) { $recorded.Add($menuPath) }
            Write-Host "[Launcher] Guarded $($edits.Count) dxgi.dll auto-delete rule(s) in $menuPath (backup: $(Split-Path -Leaf $bakPath); restored on uninstall)." -ForegroundColor Green
        } catch {
            Write-Host "[Launcher] NOTE: Could not inspect/guard $menuPath ($($_.Exception.Message))." -ForegroundColor Yellow
        }
    }

    if ($recorded.Count -gt 0) {
        try {
            Set-Content -LiteralPath $markerPath -Value $recorded -Encoding UTF8
        } catch {}
    }
}

function Restore-LauncherMenuPs1Dxgi([string]$TargetDir, [string]$StuffDir) {
    $toCheck = New-Object System.Collections.Generic.List[string]
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)

    $markerPath = Join-Path $StuffDir ".menyoo_patched_menu_ps1"
    if (Test-Path -LiteralPath $markerPath -PathType Leaf) {
        foreach ($ln in @(Get-Content -LiteralPath $markerPath -ErrorAction SilentlyContinue)) {
            $t = "$ln".Trim()
            if ($t -and $seen.Add($t)) { $toCheck.Add($t) }
        }
    }
    foreach ($cand in @(Get-LauncherMenuPs1Candidates $TargetDir)) {
        if ($seen.Add($cand)) { $toCheck.Add($cand) }
    }

    foreach ($menuPath in $toCheck) {
        $bakPath = "$menuPath.menyoo.bak"
        if (Test-Path -LiteralPath $bakPath -PathType Leaf) {
            try {
                if (Test-Path -LiteralPath $menuPath -PathType Leaf) {
                    $fi = Get-Item -LiteralPath $menuPath -Force -ErrorAction SilentlyContinue
                    if ($fi -and $fi.IsReadOnly) { $fi.IsReadOnly = $false }
                }
                Move-Item -LiteralPath $bakPath -Destination $menuPath -Force
                Write-Host "[Uninstall] Restored original $menuPath from $(Split-Path -Leaf $bakPath)." -ForegroundColor Yellow
            } catch {
                Write-Host "[Uninstall] Could not restore $menuPath from backup ($($_.Exception.Message))." -ForegroundColor Yellow
            }
        }
    }
}

function Install-IntoGameFolder([string]$Dir, [bool]$AllowRedirect = $false) {
    $Dir = $Dir.Trim().Trim('"')
    if ($Dir.Length -gt 3) { $Dir = $Dir.TrimEnd('\', '/') }
    if (-not $Dir -or -not (Test-Path -LiteralPath $Dir -PathType Container)) {
        throw "Folder not found: '$Dir'"
    }
    $Dir = (Resolve-Path -LiteralPath $Dir).Path

    # Clear Windows Mark-of-the-Web (Zone.Identifier) on downloaded Release binaries so SmartScreen/LoadLibrary never blocks dxgi.dll.
    Unblock-MenyooFiles $RepoRoot

    # Detect whether the picked folder actually contains a DirectX 12 executable vs a GUI launcher/data folder!
    $hasMsGameCfg = Test-Path -LiteralPath (Join-Path $Dir "MicrosoftGame.Config")
    $hasD3D12Core = (Test-Path -LiteralPath (Join-Path $Dir "D3D12\D3D12Core.dll")) -or (Test-Path -LiteralPath (Join-Path $Dir "D3D12Core.dll"))
    $exes = @(Get-ChildItem -LiteralPath $Dir -Filter "*.exe" -File -ErrorAction SilentlyContinue)
    $dx12Exes = @($exes | Where-Object { Test-ExeImportsDx12 $_.FullName })

    if ($dx12Exes.Count -eq 0 -and (-not $hasD3D12Core)) {
        $companions = @(Find-CompanionDx12EngineDirs $Dir)
        if ($companions.Count -gt 0) {
            Write-Host ""
            if ($exes.Count -eq 0) {
                Write-Host "  [!] PARENT FOLDER DETECTED: '$Dir'" -ForegroundColor Yellow
                Write-Host "      No .exe was found directly in this folder -- dxgi.dll MUST go inside the .exe subfolder!" -ForegroundColor Yellow
                Write-Host "      (For example, if your runner lives inside a '\bin\' subfolder, pick that '\bin\' folder.)" -ForegroundColor Yellow
            } else {
                Write-Host "  [!] GUI LAUNCHER / WRAPPER FOLDER DETECTED: '$Dir'" -ForegroundColor Yellow
                Write-Host "      None of the .exe files here directly import d3d12.dll / dxgi.dll." -ForegroundColor Yellow
                Write-Host "      Installing dxgi.dll next to a GUI launcher will NOT load inside the game!" -ForegroundColor Yellow
            }
            Write-Host ""
            Write-Host "      Found the actual DirectX 12 engine .exe folder(s):" -ForegroundColor Green
            for ($i = 0; $i -lt $companions.Count; $i++) {
                $c = $companions[$i]
                Write-Host ("        [{0}] {1}  ({2})" -f ($i + 1), $c.Dir, ($c.Exes -join ", ")) -ForegroundColor Cyan
            }
            Write-Host ""
            if ($AllowRedirect) {
                $ans = Read-Host "  Press Enter to install into [1], enter a number, or type 'H' to force install in original folder"
                $t = $ans.Trim()
                if (-not $t) {
                    $Dir = $companions[0].Dir
                    Write-Host "  [Redirect] Installing into: $Dir" -ForegroundColor Green
                } elseif ($t -match '^\d+$') {
                    $pickIdx = [int]$t - 1
                    if ($pickIdx -ge 0 -and $pickIdx -lt $companions.Count) {
                        $Dir = $companions[$pickIdx].Dir
                        Write-Host "  [Redirect] Installing into: $Dir" -ForegroundColor Green
                    }
                } elseif ($t -ine "H") {
                    Write-Host "  [Redirect] Installing into: $($companions[0].Dir)" -ForegroundColor Green
                    $Dir = $companions[0].Dir
                }
            } else {
                Write-Host "      Tip: Re-run with -GameDir `"$($companions[0].Dir)`" to install into the real DX12 engine .exe folder." -ForegroundColor Yellow
            }
            # Refresh checks for the resolved target folder
            $hasMsGameCfg = Test-Path -LiteralPath (Join-Path $Dir "MicrosoftGame.Config")
            $hasD3D12Core = (Test-Path -LiteralPath (Join-Path $Dir "D3D12\D3D12Core.dll")) -or (Test-Path -LiteralPath (Join-Path $Dir "D3D12Core.dll"))
            $exes = @(Get-ChildItem -LiteralPath $Dir -Filter "*.exe" -File -ErrorAction SilentlyContinue)
            $dx12Exes = @($exes | Where-Object { Test-ExeImportsDx12 $_.FullName })
        }
    }

    if ($hasMsGameCfg) {
        Write-Host ""
        Write-Host "  [!] WARNING: MicrosoftGame.Config detected in '$Dir'!" -ForegroundColor Yellow
        Write-Host "      If you launch this game through a PC runner/emulator," -ForegroundColor Yellow
        Write-Host "      you MUST install dxgi.dll into the RUNNER .exe folder (NOT the game data folder)!" -ForegroundColor Yellow
        Write-Host ""
    } elseif ($exes.Count -eq 0) {
        Write-Host ""
        Write-Host "  [!] WARNING: No .exe found in '$Dir'!" -ForegroundColor Yellow
        Write-Host "      You likely picked a parent folder instead of the folder containing your .exe." -ForegroundColor Yellow
        Write-Host "      dxgi.dll MUST sit in the EXACT folder as your game or runner .exe (for example, '...\bin\')." -ForegroundColor Yellow
        $nestedExes = @(Get-ChildItem -LiteralPath $Dir -Directory -ErrorAction SilentlyContinue | Select-Object -First 25 | ForEach-Object {
            Get-ChildItem -LiteralPath $_.FullName -Filter "*.exe" -File -ErrorAction SilentlyContinue
            $binSub = Join-Path $_.FullName "bin"
            if (Test-Path -LiteralPath $binSub -PathType Container) {
                Get-ChildItem -LiteralPath $binSub -Filter "*.exe" -File -ErrorAction SilentlyContinue
            }
        } | Select-Object -First 5)
        if ($nestedExes.Count -gt 0) {
            Write-Host "      Hint -- found .exe file(s) inside nearby subfolder(s):" -ForegroundColor Cyan
            foreach ($ne in $nestedExes) {
                Write-Host ("        -> {0}  ({1})" -f $ne.DirectoryName, $ne.Name) -ForegroundColor White
            }
        }
        Write-Host ""
    } elseif ($dx12Exes.Count -eq 0 -and (-not $hasD3D12Core)) {
        Write-Host ""
        Write-Host "  [!] NOTE: None of the .exe files in '$Dir' statically import d3d12.dll / dxgi.dll." -ForegroundColor Yellow
        Write-Host "      If this is a desktop GUI launcher that spawns a separate engine .exe elsewhere," -ForegroundColor Yellow
        Write-Host "      install dxgi.dll into that engine .exe folder instead. (Check menyooStuff\menyoo_proxy.log after launch!)" -ForegroundColor Yellow
        Write-Host ""
    }

    $bins = Ensure-Built

    $srcDll = $bins.Dll
    if (-not $srcDll -or -not (Test-Path -LiteralPath $srcDll)) {
        throw "Could not find dxgi.dll."
    }
    $dstDll = Join-Path $Dir "dxgi.dll"
    $chainDll = Join-Path $Dir "dxgi_chain.dll"
    $origDll = Join-Path $Dir "dxgi_orig.dll"
    $stuff = Join-Path $Dir "menyooStuff"
    $marker = Join-Path $stuff ".menyoo_dxgi_installed"
    $thirdPartyChainMark = Join-Path $stuff ".menyoo_chained_from_thirdparty_dxgi"

    # Clean up any accidental self-backup / self-chain of an older Menyoo dxgi.dll from a prior manual install.
    $bak = "$dstDll.bak"
    if ((Test-Path -LiteralPath $bak) -and (Test-IsMenyooProxyDll $bak)) {
        Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue
        Write-Host "[Upgrade] Removed stale Menyoo self-backup: $bak" -ForegroundColor Yellow
    }
    if ((Test-Path -LiteralPath $chainDll) -and (Test-IsMenyooProxyDll $chainDll)) {
        Remove-Item -LiteralPath $chainDll -Force -ErrorAction SilentlyContinue
        Write-Host "[Upgrade] Removed stale Menyoo self-chain DLL: $chainDll" -ForegroundColor Yellow
    }
    if ((Test-Path -LiteralPath $origDll) -and (Test-IsMenyooProxyDll $origDll)) {
        Remove-Item -LiteralPath $origDll -Force -ErrorAction SilentlyContinue
        Write-Host "[Upgrade] Removed stale Menyoo self-orig DLL: $origDll" -ForegroundColor Yellow
    }

    # Preserve ANY non-Menyoo dxgi.dll (camera mod, ultrawide mod, ReShade, OptiScaler, Special K, Streamline)
    # as `dxgi_chain.dll` so users NEVER lose another mod's dxgi.dll -- and refresh `dxgi_chain.dll` cleanly
    # when reinstalling over an updated third-party `dxgi.dll` we previously chained!
    $preservedThirdPartyTarget = ""
    if ((Test-Path -LiteralPath $dstDll -PathType Leaf) -and (-not (Test-IsMenyooProxyDll $dstDll))) {
        $modDesc = ""
        $modKb = 0
        try {
            $fi = Get-Item -LiteralPath $dstDll -ErrorAction SilentlyContinue
            if ($fi) {
                $modKb = [math]::Round($fi.Length / 1KB, 1)
                $vi = $fi.VersionInfo
                if ($vi) {
                    $parts = @($vi.ProductName, $vi.FileDescription) | Where-Object { $_ -and $_.Trim() } | Select-Object -Unique
                    if ($parts.Count -gt 0) { $modDesc = ($parts -join " / ").Trim() }
                }
            }
        } catch {}
        $modTag = if ($modDesc) { "$modDesc ($modKb KB)" } else { "$modKb KB third-party mod DLL" }

        if (-not (Test-Path -LiteralPath $chainDll -PathType Leaf)) {
            Copy-Item -LiteralPath $dstDll -Destination $chainDll -Force
            $preservedThirdPartyTarget = $chainDll
        } else {
            $sameAsChain = $false
            try {
                $hDst = (Get-FileHash -LiteralPath $dstDll -Algorithm SHA256).Hash
                $hChain = (Get-FileHash -LiteralPath $chainDll -Algorithm SHA256).Hash
                $sameAsChain = ($hDst -eq $hChain)
            } catch {}
            if ($sameAsChain) {
                $preservedThirdPartyTarget = $chainDll
            } elseif (Test-Path -LiteralPath $thirdPartyChainMark -PathType Leaf) {
                # User upgraded their third-party mod's dxgi.dll after a previous Menyoo install:
                # back up the older dxgi_chain.dll and promote the NEW dxgi.dll into dxgi_chain.dll!
                Copy-Item -LiteralPath $chainDll -Destination "$chainDll.prev.bak" -Force -ErrorAction SilentlyContinue
                Copy-Item -LiteralPath $dstDll -Destination $chainDll -Force
                $preservedThirdPartyTarget = $chainDll
            } else {
                # User manually placed a separate dxgi_chain.dll; keep it intact and back up this dxgi.dll.
                Copy-Item -LiteralPath $dstDll -Destination $bak -Force
                $preservedThirdPartyTarget = $bak
            }
        }
        Write-Host ""
        Write-Host "  [!] EXISTING THIRD-PARTY 'dxgi.dll' DETECTED ($modTag)!" -ForegroundColor Yellow
        Write-Host "      Preserved safely as: $(Split-Path -Leaf $preservedThirdPartyTarget) (NOT deleted or overwritten!)" -ForegroundColor Green
        Write-Host "      Menyoo DX12 will automatically chain-load it on startup so BOTH mods work together" -ForegroundColor Green
        Write-Host "      (e.g. camera / ultrawide / ReShade / OptiScaler), and Uninstall restores your original dxgi.dll." -ForegroundColor Cyan
        Write-Host ""
    }

    Copy-ProxyDllSafe $srcDll $dstDll $Dir
    try { Unblock-File -LiteralPath $dstDll -ErrorAction SilentlyContinue } catch {}
    Stage-StuffDir $stuff
    Set-Content -LiteralPath $marker -Value "menyoo-dx12-proxy" -Encoding ASCII
    if ($preservedThirdPartyTarget -and ($preservedThirdPartyTarget -ieq $chainDll)) {
        Set-Content -LiteralPath $thirdPartyChainMark -Value "dxgi.dll" -Encoding ASCII
    }
    Register-InstalledMenyooDir $Dir
    Resolve-ConflictingUltrawideDxgi $Dir $stuff $AllowRedirect
    Protect-LauncherMenuPs1Dxgi $Dir $stuff
    try {
        if (Test-Path -LiteralPath $chainDll -PathType Leaf) {
            Unblock-File -LiteralPath $chainDll -ErrorAction SilentlyContinue
        }
        if (Test-Path -LiteralPath $origDll -PathType Leaf) {
            Unblock-File -LiteralPath $origDll -ErrorAction SilentlyContinue
        }
        Unblock-MenyooFiles $stuff
    } catch {}

    # Drop a 1-click uninstaller right into the target folder.
    $uninst = Join-Path $Dir "Uninstall-Menyoo.cmd"
    @"
@echo off
title Menyoo DX12 - Uninstaller
echo Removing Menyoo DX12 (dxgi.dll, menyooStuff, Uninstall-Menyoo.cmd)...
if exist "%~dp0dxgi.dll" del /f /q "%~dp0dxgi.dll"
if exist "%~dp0menyooStuff\.menyoo_chained_from_thirdparty_dxgi" (
    if exist "%~dp0dxgi_chain.dll" if not exist "%~dp0dxgi.dll" (
        ren "%~dp0dxgi_chain.dll" "dxgi.dll"
        echo Restored previous third-party dxgi.dll from dxgi_chain.dll.
    )
)
if exist "%~dp0dxgi.dll.bak" if not exist "%~dp0dxgi.dll" (
    ren "%~dp0dxgi.dll.bak" "dxgi.dll"
    echo Restored previous dxgi.dll from backup.
)
if exist "%~dp0menyooStuff\.menyoo_chained_from_ultrawide" (
    if exist "%~dp0dxgi_chain.dll" if not exist "%~dp0ultrawide\dxgi.dll" (
        if not exist "%~dp0ultrawide" mkdir "%~dp0ultrawide"
        move /y "%~dp0dxgi_chain.dll" "%~dp0ultrawide\dxgi.dll" >nul
        echo Restored ultrawide\dxgi.dll from dxgi_chain.dll.
    )
)
if exist "%~dp0ultrawide\dxgi.dll.disabled" if not exist "%~dp0ultrawide\dxgi.dll" (
    ren "%~dp0ultrawide\dxgi.dll.disabled" "dxgi.dll"
    echo Restored ultrawide\dxgi.dll from disabled state.
)
if exist "%~dp0menu.ps1.menyoo.bak" (
    move /y "%~dp0menu.ps1.menyoo.bak" "%~dp0menu.ps1" >nul
    echo Restored original menu.ps1 from backup.
)
if exist "%~dp0..\menu.ps1.menyoo.bak" if exist "%~dp0menyooStuff\.menyoo_patched_menu_ps1" (
    move /y "%~dp0..\menu.ps1.menyoo.bak" "%~dp0..\menu.ps1" >nul
    echo Restored original parent menu.ps1 from backup.
)
if exist "%~dp0menyooStuff" rmdir /s /q "%~dp0menyooStuff"
echo Done! Menyoo DX12 removed cleanly (your game files and saves were not touched).
pause
del /f /q "%~f0" >nul 2>&1
"@ | Set-Content -LiteralPath $uninst -Encoding ASCII

    Write-Host ""
    Write-Host "  Installed Menyoo DX12 successfully!" -ForegroundColor Cyan
    Write-Host "  Game / Runner folder : $Dir" -ForegroundColor White
    Write-Host "  Proxy DLL            : $dstDll" -ForegroundColor White
    Write-Host "  Config & Previews    : $stuff" -ForegroundColor White
    Write-Host "  Log (after launch)   : $stuff\menyoo_proxy.log" -ForegroundColor White
    if (Test-Path -LiteralPath (Join-Path $Dir "dxgi_chain.dll") -PathType Leaf) {
        Write-Host "  Chained DXGI Mod     : $(Join-Path $Dir 'dxgi_chain.dll') (auto-chained)" -ForegroundColor Green
    } elseif (Test-Path -LiteralPath (Join-Path $Dir "dxgi_orig.dll") -PathType Leaf) {
        Write-Host "  Chained DXGI Mod     : $(Join-Path $Dir 'dxgi_orig.dll') (auto-chained)" -ForegroundColor Green
    }
    $installedRvasPath = "$stuff\rvas.json"
    $instSchema = Get-RvaSchemaVersion $installedRvasPath
    $instRvas   = Get-PopulatedRvaCount $installedRvasPath
    $expSchema  = Get-RvaSchemaVersion "$RepoRoot\config\rvas.example.json"
    if ($instRvas -gt 0) {
        $schemaTag  = if ($expSchema -gt 0 -and $instSchema -lt $expSchema) { "Built-in v$expSchema + v$instSchema override ($instRvas entries)" } elseif ($instSchema -gt 0) { "v$instSchema ($instRvas entries -- OK)" } else { "$instRvas entries" }
        Write-Host "  RVA Database         : $schemaTag" -ForegroundColor Green
    } else {
        $embVer = if ($expSchema -gt 0) { "Schema v$expSchema " } else { "" }
        Write-Host "  RVA Database         : Built-in embedded (${embVer}inside dxgi.dll -- ready to play!)" -ForegroundColor Green
    }
    Write-Host "  Uninstaller          : $uninst" -ForegroundColor DarkGray
    Write-Host ""
    Write-Host "  NEXT STEPS:" -ForegroundColor Green
    Write-Host "   1. Launch your game normally." -ForegroundColor White
    Write-Host "   2. Press F7 (or RB + D-Pad Left on controller) in-game!" -ForegroundColor White
    Write-Host ""
}

function Get-InstallRegistryPath {
    if (-not $env:LOCALAPPDATA) { return "" }
    return Join-Path $env:LOCALAPPDATA "MenyooDX12\installed_dirs.txt"
}

function Register-InstalledMenyooDir([string]$Dir) {
    $reg = Get-InstallRegistryPath
    if (-not $reg -or -not $Dir) { return }
    try {
        $norm = (Resolve-Path -LiteralPath $Dir).Path
        $parent = Split-Path -Parent $reg
        if (-not (Test-Path -LiteralPath $parent)) {
            New-Item -ItemType Directory -Path $parent -Force | Out-Null
        }
        $existing = @()
        if (Test-Path -LiteralPath $reg -PathType Leaf) {
            $existing = @(Get-Content -LiteralPath $reg -ErrorAction SilentlyContinue | Where-Object { $_ -and $_.Trim() })
        }
        $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
        $list = New-Object System.Collections.Generic.List[string]
        foreach ($p in $existing) {
            $t = $p.Trim()
            if ($t -and $seen.Add($t)) { $list.Add($t) }
        }
        if ($seen.Add($norm)) { $list.Add($norm) }
        Set-Content -LiteralPath $reg -Value $list -Encoding UTF8
    } catch {}
}

function Unregister-InstalledMenyooDir([string]$Dir) {
    $reg = Get-InstallRegistryPath
    if (-not $reg -or (-not (Test-Path -LiteralPath $reg -PathType Leaf))) { return }
    try {
        $norm = $Dir.Trim().Trim('"')
        try { $norm = (Resolve-Path -LiteralPath $norm).Path } catch {}
        $kept = @(Get-Content -LiteralPath $reg -ErrorAction SilentlyContinue | Where-Object {
            $t = "$($_)".Trim()
            $t -and (-not $t.Equals($norm, [System.StringComparison]::OrdinalIgnoreCase))
        })
        if ($kept.Count -gt 0) {
            Set-Content -LiteralPath $reg -Value $kept -Encoding UTF8
        } else {
            Remove-Item -LiteralPath $reg -Force -ErrorAction SilentlyContinue
        }
    } catch {}
}

function Test-HasMenyooInstall([string]$Dir) {
    if (-not $Dir -or (-not (Test-Path -LiteralPath $Dir -PathType Container))) { return $false }
    try {
        $norm = (Resolve-Path -LiteralPath $Dir).Path
        # Never treat the Release ZIP extraction folder itself as an installed game folder!
        if ($norm.Equals($RepoRoot, [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
    } catch { return $false }
    $marker = Join-Path $Dir "menyooStuff\.menyoo_dxgi_installed"
    if (Test-Path -LiteralPath $marker -PathType Leaf) { return $true }
    $dll = Join-Path $Dir "dxgi.dll"
    if ((Test-Path -LiteralPath $dll -PathType Leaf) -and (Test-IsMenyooProxyDll $dll)) { return $true }
    return $false
}

function Find-InstalledMenyooDirs {
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    $found = New-Object System.Collections.ArrayList

    $tryAdd = {
        param([string]$CandDir)
        if (-not $CandDir -or (-not (Test-Path -LiteralPath $CandDir -PathType Container))) { return }
        try { $norm = (Resolve-Path -LiteralPath $CandDir).Path } catch { return }
        if ($seen.Contains($norm)) { return }
        if (Test-HasMenyooInstall $norm) {
            [void]$seen.Add($norm)
            [void]$found.Add($norm)
        }
    }

    $scanRoot = {
        param([string]$Root)
        if (-not $Root -or (-not (Test-Path -LiteralPath $Root -PathType Container))) { return }
        foreach ($sub in @("", "engine", "bin", "bin\x64", "Binaries\Win64", "app", "runtime", "target\release", "target\diagfast", "target\diag")) {
            $d = if ($sub) { Join-Path $Root $sub } else { $Root }
            & $tryAdd $d
        }
        $targetDir = Join-Path $Root "target"
        if (Test-Path -LiteralPath $targetDir -PathType Container) {
            foreach ($proj in @(Get-ChildItem -LiteralPath $targetDir -Directory -ErrorAction SilentlyContinue)) {
                & $tryAdd $proj.FullName
                foreach ($prof in @("release", "diagfast", "diag", "debug")) {
                    & $tryAdd (Join-Path $proj.FullName $prof)
                }
            }
        }
    }

    # 1. Previously recorded installs from Install-Menyoo.cmd.
    $reg = Get-InstallRegistryPath
    if ($reg -and (Test-Path -LiteralPath $reg -PathType Leaf)) {
        foreach ($line in @(Get-Content -LiteralPath $reg -ErrorAction SilentlyContinue)) {
            $t = "$line".Trim()
            if ($t) { & $tryAdd $t }
        }
    }

    # 2. Auto-detect installed engine/launcher folders under %LOCALAPPDATA% (e.g. desktop GUI launchers / companion engines).
    if ($env:LOCALAPPDATA -and (Test-Path -LiteralPath $env:LOCALAPPDATA -PathType Container)) {
        foreach ($appDir in @(Get-ChildItem -LiteralPath $env:LOCALAPPDATA -Directory -ErrorAction SilentlyContinue)) {
            if ($appDir.Name -match '^(Microsoft|Packages|Temp|Programs|Google|Mozilla|NVIDIA|AMD|Intel|Steam|EpicGamesLauncher|CrashDumps|D3DSCache|NuGet|pip|uv|cache|npm|Yarn)$') { continue }
            & $scanRoot $appDir.FullName
        }
    }

    # 3. Inspect %APPDATA%\*\config.json & settings.json for companion engine install directories.
    if ($env:APPDATA -and (Test-Path -LiteralPath $env:APPDATA -PathType Container)) {
        foreach ($appDir in @(Get-ChildItem -LiteralPath $env:APPDATA -Directory -ErrorAction SilentlyContinue)) {
            foreach ($cfgName in @("config.json", "settings.json")) {
                $cfgFile = Join-Path $appDir.FullName $cfgName
                if (Test-Path -LiteralPath $cfgFile -PathType Leaf) {
                    try {
                        $cj = Get-Content -LiteralPath $cfgFile -Raw -ErrorAction Stop | ConvertFrom-Json
                        foreach ($prop in @("installDir", "install_dir", "workspace", "engineDir", "engine_dir")) {
                            $pv = $cj.$prop
                            if ($pv -is [string] -and $pv.Trim() -and (Test-Path -LiteralPath $pv.Trim() -PathType Container)) {
                                & $scanRoot $pv.Trim()
                            }
                        }
                    } catch {}
                }
            }
        }
    }

    return @($found)
}

function Uninstall-FromGameFolder([string]$Dir) {
    $Dir = $Dir.Trim().Trim('"')
    if (-not $Dir -or -not (Test-Path -LiteralPath $Dir -PathType Container)) {
        throw "Folder not found: '$Dir'"
    }
    $Dir = (Resolve-Path -LiteralPath $Dir).Path
    if ($Dir.Equals($RepoRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to uninstall from the Release ZIP staging folder '$Dir'. Pick your game or engine .exe folder instead."
    }

    # If user picked a GUI launcher folder, check whether Menyoo is actually installed in its companion engine folder.
    if (-not (Test-HasMenyooInstall $Dir)) {
        $companions = @(Find-CompanionDx12EngineDirs $Dir | Where-Object { Test-HasMenyooInstall $_.Dir })
        if ($companions.Count -gt 0) {
            Write-Host "[Uninstall] Detected Menyoo installation in companion DX12 engine folder: $($companions[0].Dir)" -ForegroundColor Yellow
            $Dir = $companions[0].Dir
        }
    }

    $dstDll  = Join-Path $Dir "dxgi.dll"
    $bak     = "$dstDll.bak"
    $stuff   = Join-Path $Dir "menyooStuff"
    $marker  = Join-Path $stuff ".menyoo_dxgi_installed"
    $uninst  = Join-Path $Dir "Uninstall-Menyoo.cmd"

    $removedAny = $false
    if (Test-Path -LiteralPath $dstDll -PathType Leaf) {
        if ((Test-Path -LiteralPath $marker -PathType Leaf) -or (Test-IsMenyooProxyDll $dstDll)) {
            Remove-Item -LiteralPath $dstDll -Force
            Write-Host "[Uninstall] Removed $dstDll" -ForegroundColor Green
            $removedAny = $true
        } else {
            Write-Host "[Uninstall] Skipped $dstDll (does not look like Menyoo DX12 proxy -- left untouched)" -ForegroundColor Yellow
        }
    }
    $chainMark  = Join-Path $stuff ".menyoo_chained_from_ultrawide"
    $thirdPartyChainMark = Join-Path $stuff ".menyoo_chained_from_thirdparty_dxgi"
    $chainDll   = Join-Path $Dir "dxgi_chain.dll"
    $uwDir      = Join-Path $Dir "ultrawide"
    $uwDll      = Join-Path $uwDir "dxgi.dll"
    $uwDisabled = "$uwDll.disabled"
    if ((Test-Path -LiteralPath $thirdPartyChainMark -PathType Leaf) -and (Test-Path -LiteralPath $chainDll -PathType Leaf) -and (-not (Test-Path -LiteralPath $dstDll -PathType Leaf))) {
        Move-Item -LiteralPath $chainDll -Destination $dstDll -Force
        Write-Host "[Uninstall] Restored previous third-party dxgi.dll from dxgi_chain.dll." -ForegroundColor Yellow
    }
    if (Test-Path -LiteralPath $bak -PathType Leaf) {
        if (-not (Test-Path -LiteralPath $dstDll -PathType Leaf)) {
            Move-Item -LiteralPath $bak -Destination $dstDll -Force
            Write-Host "[Uninstall] Restored previous third-party dxgi.dll from backup." -ForegroundColor Yellow
        }
    }
    if ((Test-Path -LiteralPath $chainMark -PathType Leaf) -and (Test-Path -LiteralPath $chainDll -PathType Leaf) -and (-not (Test-Path -LiteralPath $uwDll -PathType Leaf))) {
        if (-not (Test-Path -LiteralPath $uwDir -PathType Container)) {
            New-Item -ItemType Directory -Path $uwDir -Force | Out-Null
        }
        Move-Item -LiteralPath $chainDll -Destination $uwDll -Force
        Write-Host "[Uninstall] Restored ultrawide\dxgi.dll from dxgi_chain.dll." -ForegroundColor Yellow
    } elseif ((Test-Path -LiteralPath $uwDisabled -PathType Leaf) -and (-not (Test-Path -LiteralPath $uwDll -PathType Leaf))) {
        Move-Item -LiteralPath $uwDisabled -Destination $uwDll -Force
        Write-Host "[Uninstall] Restored ultrawide\dxgi.dll from disabled state." -ForegroundColor Yellow
    }
    Restore-LauncherMenuPs1Dxgi $Dir $stuff
    if (Test-Path -LiteralPath $stuff -PathType Container) {
        Remove-Item -LiteralPath $stuff -Recurse -Force
        Write-Host "[Uninstall] Removed $stuff" -ForegroundColor Green
        $removedAny = $true
    }
    if (Test-Path -LiteralPath $uninst -PathType Leaf) {
        Remove-Item -LiteralPath $uninst -Force
        Write-Host "[Uninstall] Removed $uninst" -ForegroundColor Green
        $removedAny = $true
    }
    Unregister-InstalledMenyooDir $Dir
    if (Test-CoopFirewallRuleExists) {
        Invoke-CoopFirewallRule -Remove
    }
    if ($removedAny) {
        Write-Host "[Uninstall] Cleanly removed Menyoo DX12 from $Dir (game files and saves untouched)." -ForegroundColor Cyan
    } else {
        Write-Host "[Uninstall] No Menyoo DX12 files found in $Dir." -ForegroundColor Yellow
    }
}

function Invoke-InteractiveUninstall {
    Write-Host "  Scanning for installed Menyoo DX12 folders..." -ForegroundColor Cyan
    $detected = @(Find-InstalledMenyooDirs)
    if ($detected.Count -gt 0) {
        Write-Host ""
        Write-Host "  Found Menyoo DX12 installed in:" -ForegroundColor Green
        for ($i = 0; $i -lt $detected.Count; $i++) {
            Write-Host ("   [{0}] {1}" -f ($i + 1), $detected[$i]) -ForegroundColor White
        }
        Write-Host "   [A] Uninstall from ALL detected folders above" -ForegroundColor Yellow
        Write-Host "   [B] Browse / pick a different folder" -ForegroundColor Cyan
        Write-Host ""
        $pick = (Read-Host "  Press Enter for [1], enter a number, [A]ll, or [B]rowse").Trim()
        if (-not $pick) {
            Uninstall-FromGameFolder $detected[0]
            return
        } elseif ($pick -ieq "A") {
            foreach ($d in $detected) { Uninstall-FromGameFolder $d }
            return
        } elseif ($pick -match '^\d+$') {
            $idx = [int]$pick - 1
            if ($idx -ge 0 -and $idx -lt $detected.Count) {
                Uninstall-FromGameFolder $detected[$idx]
                return
            }
        }
    } else {
        Write-Host "  No auto-detected installations found; please pick your game/engine folder." -ForegroundColor Yellow
    }
    $picked = Pick-FolderDialog "Pick the folder to uninstall Menyoo DX12 from"
    if (-not $picked) { $picked = Read-Host "Paste the game/runner folder path" }
    Uninstall-FromGameFolder $picked
}

function Find-AutoDetectedDx12Targets {
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    $results = New-Object System.Collections.ArrayList

    $tryCandidate = {
        param([string]$CandDir, [bool]$IsUpgradeHint = $false)
        if (-not $CandDir -or (-not (Test-Path -LiteralPath $CandDir -PathType Container))) { return }
        try { $norm = (Resolve-Path -LiteralPath $CandDir).Path } catch { return }
        if ($norm.Equals($RepoRoot, [System.StringComparison]::OrdinalIgnoreCase)) { return }
        if ($norm.StartsWith("$RepoRoot\", [System.StringComparison]::OrdinalIgnoreCase)) { return }
        if ($seen.Contains($norm)) { return }
        $dxExes = @(Get-ChildItem -LiteralPath $norm -Filter "*.exe" -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -notmatch '^(menyoo-preview|unins|setup|vc_redist|dxsetup|crashpad|updater|elevat|helper)' } |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 6 |
            Where-Object { Test-ExeImportsDx12 $_.FullName })
        if ($dxExes.Count -gt 0) {
            [void]$seen.Add($norm)
            $installed = $IsUpgradeHint -or (Test-HasMenyooInstall $norm)
            $shown = @($dxExes | Select-Object -First 3 | ForEach-Object { $_.Name })
            if ($dxExes.Count -gt 3) { $shown += "+$($dxExes.Count - 3) more" }
            [void]$results.Add([PSCustomObject]@{
                Dir       = $norm
                Exes      = $shown
                Installed = $installed
            })
        }
    }

    $scanShallowRoot = {
        param([string]$Root)
        if (-not $Root -or (-not (Test-Path -LiteralPath $Root -PathType Container))) { return }
        & $tryCandidate $Root $false
        foreach ($sub in @("bin", "bin\x64", "engine", "Binaries\Win64")) {
            & $tryCandidate (Join-Path $Root $sub) $false
        }
        $kids = @(Get-ChildItem -LiteralPath $Root -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -notmatch '^(\.|Menyoo-DX12|menyoo-dx12|menyooStuff|Microsoft|Packages|Temp|Programs|Google|Mozilla|NVIDIA|AMD|Intel|Steam|EpicGamesLauncher|CrashDumps|D3DSCache|NuGet|pip|uv|cache|npm|Yarn|node_modules|probes|scratch|target|dist)' } |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 25)
        foreach ($k in $kids) {
            & $tryCandidate $k.FullName $false
            foreach ($sub in @("bin", "bin\x64", "engine", "Binaries\Win64")) {
                & $tryCandidate (Join-Path $k.FullName $sub) $false
            }
        }
    }

    # 1. Previously installed Menyoo DX12 folders first (instant 1-key upgrade!).
    foreach ($prev in @(Find-InstalledMenyooDirs)) {
        & $tryCandidate $prev $true
    }

    # 2. Sibling folders next to the unzipped Release package (many users unzip inside Downloads\ or Games\).
    $repoParent = Split-Path -Parent $RepoRoot
    if ($repoParent -and (Test-Path -LiteralPath $repoParent -PathType Container)) {
        & $scanShallowRoot $repoParent
    }

    # 3. Standard user Downloads and Desktop folders (1-level folders + their \bin and \engine subfolders).
    if ($env:USERPROFILE) {
        foreach ($uSub in @("Downloads", "Desktop")) {
            $uDir = Join-Path $env:USERPROFILE $uSub
            if (Test-Path -LiteralPath $uDir -PathType Container) {
                & $scanShallowRoot $uDir
            }
        }
    }

    # 4. Companion engine folders configured under %LOCALAPPDATA% / %APPDATA%.
    if ($env:LOCALAPPDATA -and (Test-Path -LiteralPath $env:LOCALAPPDATA -PathType Container)) {
        foreach ($appDir in @(Get-ChildItem -LiteralPath $env:LOCALAPPDATA -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -notmatch '^(Microsoft|Packages|Temp|Programs|Google|Mozilla|NVIDIA|AMD|Intel|Steam|EpicGamesLauncher|CrashDumps|D3DSCache|NuGet|pip|uv|cache|npm|Yarn|MenyooDX12)' } |
            Select-Object -First 40)) {
            foreach ($sub in @("", "bin", "engine", "app")) {
                $d = if ($sub) { Join-Path $appDir.FullName $sub } else { $appDir.FullName }
                & $tryCandidate $d $false
            }
        }
    }

    return @($results | Select-Object -First 12)
}

function Invoke-InteractiveInstall {
    Write-Host "  Scanning for DirectX 12 game / runner .exe folders..." -ForegroundColor Cyan
    $targets = @(Find-AutoDetectedDx12Targets)
    $picked = ""
    if ($targets.Count -gt 0) {
        Write-Host ""
        Write-Host "  Auto-detected DirectX 12 game / runner folder(s):" -ForegroundColor Green
        for ($i = 0; $i -lt $targets.Count; $i++) {
            $t = $targets[$i]
            $badge = if ($t.Installed) { " [Existing Install - Upgrade]" } else { "" }
            Write-Host ("   [{0}] {1}  ({2}){3}" -f ($i + 1), $t.Dir, ($t.Exes -join ", "), $badge) -ForegroundColor White
        }
        Write-Host "   [B] Browse / pick a different folder" -ForegroundColor Cyan
        Write-Host ""
        $ans = (Read-Host "  Press Enter for [1], enter a number, or [B]rowse").Trim()
        if (-not $ans) {
            $picked = $targets[0].Dir
        } elseif ($ans -match '^\d+$') {
            $idx = [int]$ans - 1
            if ($idx -ge 0 -and $idx -lt $targets.Count) {
                $picked = $targets[$idx].Dir
            }
        }
    }
    if (-not $picked) {
        Write-Host ""
        Write-Host "  Pick the EXACT folder containing your game or runner .exe" -ForegroundColor Cyan
        Write-Host "  (Tip: if your runner's .exe lives inside a '\bin\' subfolder, pick that '\bin\' folder --" -ForegroundColor DarkGray
        Write-Host "        or pick the parent folder and the installer will auto-redirect into '\bin\'!)" -ForegroundColor DarkGray
        $picked = Pick-FolderDialog "Select the EXACT folder containing your DirectX 12 game or runner .exe (e.g. ...\bin\)"
        if (-not $picked) {
            $picked = Read-Host "  Paste the folder path containing your .exe"
        }
    }
    Install-IntoGameFolder $picked $true
}

Show-Banner

if ($AllowCoopFirewall) {
    Invoke-CoopFirewallRule
    exit 0
}

if ($RemoveCoopFirewall) {
    Invoke-CoopFirewallRule -Remove
    exit 0
}

if ($Uninstall) {
    if ($GameDir) {
        Uninstall-FromGameFolder $GameDir
        exit 0
    }
    Invoke-InteractiveUninstall
    exit 0
}

if ($Interactive -and (-not $GameDir) -and (-not $InstallDir) -and (-not $LaunchPreview)) {
    Write-Host "  Choose an option:" -ForegroundColor White
    Write-Host "   [1] Install into ANY DirectX 12 game or runner (drop-in dxgi.dll)" -ForegroundColor Green
    Write-Host "   [2] Launch Standalone Desktop Preview (test UI without a game)" -ForegroundColor Cyan
    Write-Host "   [3] Uninstall Menyoo DX12 (auto-detect or pick folder)" -ForegroundColor Yellow
    Write-Host "   [4] Allow Co-Op UDP Ports (7788 & 27016) in Windows Firewall [Optional]" -ForegroundColor Magenta
    Write-Host ""
    $choice = Read-Host "  Enter 1, 2, 3, or 4"
    switch ($choice.Trim()) {
        "1" {
            Invoke-InteractiveInstall
            exit 0
        }
        "2" {
            $LaunchPreview = $true
        }
        "3" {
            Invoke-InteractiveUninstall
            exit 0
        }
        { $_ -eq "4" -or $_ -eq "5" } {
            Invoke-CoopFirewallRule
            exit 0
        }
        default {
            Write-Host "Cancelled." -ForegroundColor Yellow
            exit 0
        }
    }
}

if ($GameDir) {
    Install-IntoGameFolder $GameDir
    exit 0
}

# Default / Legacy preview staging mode
$TargetDir = if ($InstallDir) { [System.IO.Path]::GetFullPath($InstallDir) } else { [System.IO.Path]::GetFullPath("$RepoRoot\menyooStuff") }
Stage-StuffDir $TargetDir
$bins = Ensure-Built -RequirePreview:$LaunchPreview

if ($LaunchPreview -and (-not $bins.Exe -or (-not (Test-Path -LiteralPath $bins.Exe)))) {
    exit 0
}

Write-Host ""
Write-Host "  Ready!" -ForegroundColor Cyan
Write-Host "  Proxy DLL        : $($bins.Dll)" -ForegroundColor White
if ($bins.Exe) {
    Write-Host "  Preview launcher : $($bins.Exe)" -ForegroundColor White
}
Write-Host "  Config directory : $TargetDir" -ForegroundColor White
Write-Host ""

if ($LaunchPreview) {
    $env:MENYOO_DX12_DIR = $TargetDir
    Start-Process -FilePath $bins.Exe
}
