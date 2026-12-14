@echo off
rem Build de producao do Deployer: interface (ui/dist) + binarios release em target\dist.
rem
rem Uso: build-release.bat [all|win|linux]   (padrao: all)
rem   win    target\dist\deployer-windows-x64.exe   (cargo build --release)
rem   linux  target\dist\deployer-linux-x64         (cargo zigbuild, alvo x86_64-unknown-linux-musl)
rem   all    os dois; sem cargo-zigbuild/zig, gera so o do Windows e avisa
rem No fim gera target\dist\SHA256SUMS e, com o minisign e a chave privada (MINISIGN_KEY, padrao
rem %USERPROFILE%\.minisign\deployer.key), assina em SHA256SUMS.minisig: os arquivos da release que o
rem deployer instala pela aba Atualizacoes. O target\dist e limpo a cada execucao.
rem
rem Requisitos: Rust (cargo), Node.js 20.19+ (npm). Para o Linux: cargo install cargo-zigbuild e o zig no PATH.
rem Outra versao do Node sem mexer no PATH: set NODE_HOME=C:\caminho\do\node antes de rodar.
setlocal EnableExtensions
cd /d "%~dp0"
if defined NODE_HOME set "PATH=%NODE_HOME%;%PATH%"

set "ALVO=%~1"
if "%ALVO%"=="" set "ALVO=all"
if /i not "%ALVO%"=="all" if /i not "%ALVO%"=="win" if /i not "%ALVO%"=="linux" (
    echo Uso: %~nx0 [all^|win^|linux]
    exit /b 2
)

where cargo >nul 2>&1 || (echo [erro] cargo nao encontrado no PATH. Instale o Rust: https://rustup.rs & exit /b 1)
where node >nul 2>&1 || (echo [erro] node nao encontrado no PATH nem em NODE_HOME. Instale o Node.js 20.19+. & exit /b 1)
where npm >nul 2>&1 || (echo [erro] npm nao encontrado no PATH nem em NODE_HOME. & exit /b 1)
for /f "tokens=1,2 delims=v." %%a in ('node -v') do set /a "NODE_NUM=%%a*100+%%b"
for /f %%v in ('node -v') do echo Node %%v
if %NODE_NUM% LSS 2019 echo [aviso] dependencias da interface pedem Node 20.19+; aponte NODE_HOME para uma versao mais nova.

rem Versao do Cargo.toml: a release e publicada com a tag v<versao>.
set "VERSAO="
for /f "tokens=2 delims=#" %%a in ('cargo pkgid') do set "VERSAO=%%a"
if not defined VERSAO (echo [erro] nao foi possivel ler a versao do Cargo.toml & exit /b 1)
set "VERSAO=%VERSAO:deployer@=%"
echo Deployer %VERSAO%

rem Sem a chave publica embutida, o binario nao instala atualizacoes pelo app.
findstr /r /v /c:"^untrusted comment:" /c:"^ *$" minisign.pub >nul 2>&1 || goto :sem_chave

set "LINUX_TARGET=x86_64-unknown-linux-musl"
set "DIST=target\dist"

rem Confere as ferramentas do Linux antes de gastar tempo compilando.
set "FAZ_LINUX=0"
if /i "%ALVO%"=="win" goto :ui
set "FALTA="
where cargo-zigbuild >nul 2>&1 || set "FALTA=[cargo install cargo-zigbuild]"
where zig >nul 2>&1 || set "FALTA=%FALTA% [zig no PATH: https://ziglang.org/download]"
if not defined FALTA set "FAZ_LINUX=1"
if "%FAZ_LINUX%"=="1" goto :ui
if /i not "%ALVO%"=="linux" goto :sem_linux
echo [erro] para o binario Linux falta: %FALTA%
exit /b 1
:sem_linux
echo [aviso] binario Linux pulado, falta: %FALTA%

:ui
echo.
echo == Interface (ui) ==
pushd ui
call npm ci --no-audit --no-fund || goto :falha_ui
call npm run build || goto :falha_ui
popd
rem A interface ja esta em ui\dist: o build.rs so embute, sem rodar o npm de novo.
set "DEPLOYER_SKIP_UI_BUILD=1"

if not exist "%DIST%" mkdir "%DIST%"
rem So o que esta execucao gerar: um binario velho no SHA256SUMS seria assinado como versao nova.
del /q "%DIST%\deployer-*" "%DIST%\SHA256SUMS*" >nul 2>&1

if /i "%ALVO%"=="linux" goto :linux
echo.
echo == Windows x64 ==
cargo build --release || goto :falha
copy /y target\release\deployer.exe "%DIST%\deployer-windows-x64.exe" >nul || goto :falha

:linux
if "%FAZ_LINUX%"=="0" goto :fim
echo.
echo == Linux x64 (musl, estatico) ==
rustup target list --installed | findstr /b /c:"%LINUX_TARGET%" >nul || rustup target add %LINUX_TARGET% || goto :falha
cargo zigbuild --release --target %LINUX_TARGET% || goto :falha
copy /y target\%LINUX_TARGET%\release\deployer "%DIST%\deployer-linux-x64" >nul || goto :falha

:fim
echo.
echo == SHA256SUMS e assinatura ==
rem SHA-256 pelo .NET, sem o Get-FileHash: aberto a partir do PowerShell 7 (ex.: terminal do VS Code), o
rem powershell 5.1 herda o PSModulePath do 7 e nao carrega o modulo onde o Get-FileHash fica.
powershell -NoProfile -ExecutionPolicy Bypass -Command "$ErrorActionPreference = 'Stop'; $d = Resolve-Path '%DIST%'; $sha = [Security.Cryptography.SHA256]::Create(); $l = Get-ChildItem -LiteralPath $d -File -Filter 'deployer-*' | Sort-Object Name | ForEach-Object { $s = [IO.File]::OpenRead($_.FullName); try { $h = $sha.ComputeHash($s) } finally { $s.Dispose() }; ([BitConverter]::ToString($h) -replace '-', '').ToLower() + '  ' + $_.Name }; [IO.File]::WriteAllText((Join-Path $d 'SHA256SUMS'), (($l -join [char]10) + [char]10))" || goto :falha
type "%DIST%\SHA256SUMS"
if not defined MINISIGN_KEY set "MINISIGN_KEY=%USERPROFILE%\.minisign\deployer.key"
where minisign >nul 2>&1 || goto :sem_assinatura
if not exist "%MINISIGN_KEY%" goto :sem_assinatura
echo Assinando com %MINISIGN_KEY% (pede a senha da chave)
minisign -S -s "%MINISIGN_KEY%" -m "%DIST%\SHA256SUMS" -t "deployer v%VERSAO%" || goto :falha
minisign -V -q -p minisign.pub -m "%DIST%\SHA256SUMS" || goto :chave_errada
goto :resumo

:sem_assinatura
echo [aviso] SHA256SUMS sem assinatura: minisign fora do PATH ou chave %MINISIGN_KEY% inexistente.
echo         Sem o SHA256SUMS.minisig a release nao instala pela aba Atualizacoes.

:resumo
echo.
echo == Pronto: %DIST% - versao %VERSAO% ==
for %%F in ("%DIST%\*") do echo   %%~nxF  %%~zF bytes
echo.
echo Publique no GitHub uma release com a tag v%VERSAO% e anexe todos os arquivos acima.
exit /b 0

:chave_errada
echo.
echo [erro] a assinatura nao confere com o minisign.pub do repositorio.
echo        A chave em %MINISIGN_KEY% nao e a do minisign.pub: os deployers instalados recusariam a release.
exit /b 1

:sem_chave
echo [erro] minisign.pub sem chave: o binario nao instalaria atualizacoes pelo app.
echo        Gere o par de chaves uma vez e faca commit do minisign.pub:
echo        minisign -G -f -p minisign.pub -s "%%USERPROFILE%%\.minisign\deployer.key"
echo        Veja "Publicar uma versao" no README.
exit /b 1

:falha_ui
popd
:falha
echo.
echo [erro] build interrompido.
exit /b 1
