# 打包绿色版 → Release\（发布物只有绿色版 zip；构建用 pnpm tauri build --no-bundle 即可，
# 不需要 NSIS/MSI，也不需要签名环境变量。详见 docs\RELEASE.md）
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$exe = Join-Path $root "target\release\qbilanzou.exe"
if (-not (Test-Path $exe)) { throw "未找到 release exe：$exe（先执行 pnpm tauri build）" }

$rel = Join-Path $root "Release"
New-Item -ItemType Directory -Force -Path $rel | Out-Null

# 版本号从 tauri.conf.json 读取，输出：Release\QBILanZou-<ver>-win.zip（内含 QBILanZou.exe 单文件）
$conf = Get-Content (Join-Path $root "src-tauri\tauri.conf.json") -Raw | ConvertFrom-Json
$ver = $conf.version
$zip = Join-Path $rel "QBILanZou-$ver-win.zip"
Remove-Item (Join-Path $rel "QBILanZou-*-win.zip") -Force -ErrorAction SilentlyContinue
# 构建产物名是 cargo 包名 qbilanzou.exe，先复制为 QBILanZou.exe 再压 zip，保证 zip 内条目名正确
$tmp = Join-Path $env:TEMP "QBILanZou.exe"
Copy-Item $exe $tmp -Force
Compress-Archive -Path $tmp -DestinationPath $zip -Force
Remove-Item $tmp -Force -ErrorAction SilentlyContinue

# 安装包类产物不作为发布物，顺手清掉（完整构建后残留的 bundle/nsis/wix）
foreach ($d in @("bundle", "nsis", "wix")) {
    $p = Join-Path $root "target\release\$d"
    if (Test-Path $p) {
        Remove-Item $p -Recurse -Force -ErrorAction SilentlyContinue
        "已清理 target\release\$d"
    }
}

"打包完成，Release\ 目录内容："
Get-ChildItem $rel | ForEach-Object { "{0,8:N1} MB  {1}" -f ($_.Length / 1MB), $_.Name }
