<#
.SYNOPSIS
为自建静态更新服务器生成 latest.json 清单（可直接上传至任意 Nginx / Caddy / Cloudflare R2 目录）。

.EXAMPLE
.\scripts\gen-update-manifest.ps1 `
  -SetupPath ".\dist\agy-route-v1.1.0-mihomo-20261214-windows-x86_64-setup.exe" `
  -BaseUrl "https://你的域名/agy-route" `
  -Version "1.1.0" `
  -BuildId "20261214-02" `
  -Notes "新增自动接管、弹窗选节点与联网自动更新"
#>
param(
  [Parameter(Mandatory = $true)]
  [string]$SetupPath,
  [Parameter(Mandatory = $true)]
  [string]$BaseUrl,
  [string]$Version = "1.1.0",
  [string]$BuildId = (Get-Date -Format "yyyyMMdd-01"),
  [string]$Notes = "修复已知问题并优化使用体验",
  [string]$OutPath = ".\dist\latest.json"
)

$ErrorActionPreference = 'Stop'
$item = Get-Item $SetupPath
$sha = (Get-FileHash $item.FullName -Algorithm SHA256).Hash.ToLower()
$cleanBase = $BaseUrl.TrimEnd('/')

$manifest = [ordered]@{
  version      = $Version
  tag          = "v$Version-mihomo-$BuildId"
  build_id     = $BuildId
  published_at = (Get-Date -Format "yyyy-MM-ddTHH:mm:ssK")
  notes        = $Notes
  windows_x64  = [ordered]@{
    asset_name = $item.Name
    setup_url  = "$cleanBase/$($item.Name)"
    sha256     = $sha
  }
}

$manifest | ConvertTo-Json -Depth 4 | Set-Content -Path $OutPath -Encoding UTF8
Write-Host "已生成更新清单: $OutPath"
Write-Host "  安装包: $($item.Name) ($([math]::Round($item.Length/1MB,2)) MB)"
Write-Host "  SHA256: $sha"
Write-Host "  只需将 $OutPath 与安装包上传至 $cleanBase/ 并在软件「设置 → 常规」填入 $cleanBase/latest.json 即可。"
