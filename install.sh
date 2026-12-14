#!/bin/sh
# Instala o deployer como servico systemd a partir das releases do GitHub, ou atualiza uma
# instalacao feita por ele. Precisa de root, systemd, curl e Linux x86_64.
#
#   curl -fsSL https://raw.githubusercontent.com/deverity/deployer/master/install.sh | sudo sh
#   curl -fsSL .../install.sh | sudo sh -s -- --version 0.2.0 --addr 127.0.0.1:8099
#
# Passos: consulta a release (a estavel mais recente ou --version), baixa o deployer-linux-x64 e o
# SHA256SUMS, confere o hash e a versao que o binario informa, cria a conta do servico, instala em
# /opt/deployer (pasta da conta: o atualizador do app troca o executavel ali), cria a pasta de
# dados, o /etc/deployer/deployer.env e a unit deployer.service e inicia o servico.
# Rodar de novo atualiza o executavel; dados, config.json e deployer.env ficam como estao.
#
# Tudo roda dentro de main, no fim do arquivo: com "curl | sh", nada executa antes de o script
# chegar inteiro.

set -eu
umask 022

DEFAULT_REPO=deverity/deployer
API=https://api.github.com
SERVICE=deployer
UNIT=/etc/systemd/system/deployer.service
ENV_DIR=/etc/deployer
ENV_FILE=$ENV_DIR/deployer.env
NL='
'

info() { printf '%s\n' "$*"; }
warn() { printf 'aviso: %s\n' "$*" >&2; }
die() {
    printf 'erro: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Instala o deployer como serviço systemd a partir das releases do GitHub.

Uso: install.sh [opções]        com o pipe: curl ... | sudo sh -s -- [opções]

  --version X.Y.Z   versão a instalar (padrão: a release estável mais recente)
  --user NOME       conta que roda o serviço, criada se não existir (padrão: deployer)
  --dir PASTA       pasta só do executável; a conta grava nela (padrão: /opt/deployer)
  --data PASTA      pasta de dados (padrão: /var/lib/deployer)
  --addr IP:PORTA   endereço de escuta, gravado em /etc/deployer/deployer.env
  --repo DONO/NOME  repositório das releases (padrão: deverity/deployer)
  -h, --help        esta ajuda

Repositório privado: sudo GITHUB_TOKEN=<token> sh (token só com leitura de Contents).
Ele fica em /etc/deployer/deployer.env (DEPLOYER_UPDATE_TOKEN) para o atualizador do app.
Rodando de novo, a conta e as pastas não informadas vêm da unit já instalada.
EOF
}

# VALOR casa com a regex estendida? Recusa quebra de linha.
matches() {
    case $2 in *"$NL"*) return 1 ;; esac
    printf '%s\n' "$2" | grep -Eq -- "$1"
}

version_ok() { matches '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' "$1"; }

# A > B comparando so X.Y.Z (pre-releases e o atualizador do app que resolvem).
version_gt() {
    printf '%s %s\n' "${1%%-*}" "${2%%-*}" | awk '{
        split($1, a, "."); split($2, b, ".")
        for (i = 1; i <= 3; i++) if (a[i] + 0 != b[i] + 0) exit !(a[i] + 0 > b[i] + 0)
        exit 1
    }'
}

# Sem espacos, aspas, '%' ou '$': o caminho entra cru na unit do systemd.
safe_path() {
    matches '^/[A-Za-z0-9._/-]*[A-Za-z0-9._-]$' "$2" ||
        die "$1 precisa ser um caminho absoluto só com letras, números, '.', '_', '-' e '/': '$2'"
    case /$2/ in */../* | */./*) die "$1 não pode ter '.' nem '..': $2" ;; esac
}

# Valor da primeira chave CHAVE (string) do JSON na entrada; vazio se nao houver.
json_get() {
    grep -oE "\"$1\": *\"[^\"]*\"" | head -n 1 | sed 's/.*"\([^"]*\)"$/\1/'
}

# Roda com a conta do servico. As pastas do executavel e de dados sao dela, e quem cria pipelines
# roda comandos com essa conta: como root, um link deixado ali desviaria leituras e gravacoes.
as_service() {
    if [ "$USER_NAME" = root ]; then "$@"; else runuser -u "$USER_NAME" -- "$@"; fi
}

# Conteudo de um arquivo da pasta de dados (vazio se nao houver), lido com a conta do servico.
data_file() {
    [ -e "$DATA/$1" ] || return 0
    as_service cat "$DATA/$1" 2>/dev/null || :
}

env_get() {
    [ -r "$ENV_FILE" ] || return 0
    sed -n "s/^$1=//p" "$ENV_FILE" | tail -n 1 | sed 's/^"\(.*\)"$/\1/'
}

env_set() {
    [ "$(env_get "$1")" != "$2" ] || return 0
    (
        umask 077
        { grep -v "^$1=" "$ENV_FILE" || :; printf '%s=%s\n' "$1" "$2"; } >"$ENV_FILE.new"
    )
    mv -f "$ENV_FILE.new" "$ENV_FILE"
    CHANGED=1
}

# GET no GitHub gravando o corpo em DESTINO; imprime o status HTTP (000 sem conexao). O token vai
# num arquivo de cabecalho para nao aparecer no ps, e o curl nao o repassa no redirect para outro
# host (download dos arquivos).
github() {
    gh_url=$1 gh_out=$2 gh_accept=$3
    set -- -sSL --proto =https --proto-redir =https --connect-timeout 20 --retry 2 \
        -H "Accept: $gh_accept" -H 'X-GitHub-Api-Version: 2022-11-28' -A deployer-install \
        -o "$gh_out" -w '%{http_code}'
    [ -z "$TOKEN" ] || set -- "$@" -H "@$WORK/auth"
    curl "$@" "$gh_url" || :
}

download() {
    dl_status=$(github "$1" "$2" application/octet-stream)
    [ "$dl_status" = 200 ] || die "falha ao baixar ${2##*/} (HTTP ${dl_status:-sem resposta})"
}

# URL da API do arquivo NOME da release (serve para repositorio publico e privado). No JSON de
# cada asset, o "url" vem antes do "name"; o "url" do uploader vem depois e e ignorado.
asset_url() {
    grep -oE '"(url|name)": *"[^"]*"' "$WORK/release.json" | awk -v want="$1" '
        { value = $0; sub(/^"[a-z]+": *"/, "", value); sub(/"$/, "", value) }
        /^"url"/ { url = (value ~ /\/releases\/assets\/[0-9]+$/) ? value : ""; next }
        value == want && url != "" { print url; exit }'
}

# Versao que o executavel informa (--version); vazio se nao responder, como os builds anteriores
# ao atualizador. Roda com a conta do servico (veja as_service).
binary_version() {
    if command -v timeout >/dev/null 2>&1; then set -- timeout 10 "$1"; fi
    bv=$(cd / && as_service "$@" --version 2>/dev/null | head -n 1) || bv=
    if version_ok "$bv"; then printf '%s\n' "$bv"; fi
}

# Poe o arquivo ORIGEM no lugar do executavel; com VERSAO, confere antes o que ele informa. Grava
# com a conta do servico (veja as_service) e na pasta final: o /tmp pode ser noexec, e o arquivo
# ganha o contexto SELinux da pasta. A troca e um rename: o servico nunca ve meio arquivo.
put_binary() {
    STAGED=$DIR/.deployer.install
    as_service sh -c 'umask 022 && cat >"$1" && chmod 755 "$1"' sh "$STAGED" <"$1" ||
        die "a conta $USER_NAME não conseguiu gravar em $DIR"
    if [ -n "${2:-}" ]; then
        pb_got=$(binary_version "$STAGED")
        [ "$pb_got" = "$2" ] || die "o binário baixado diz ser a versão '${pb_got:-?}', não a $2"
    fi
    as_service mv -f "$STAGED" "$BIN"
    STAGED=
    if command -v restorecon >/dev/null 2>&1; then restorecon "$BIN" || :; fi
}

restart_service() {
    # O codigo de instalacao muda a cada inicio: o antigo nao vale mais.
    rm -f "$DATA/setup-code.txt"
    systemctl reset-failed "$SERVICE" 2>/dev/null || :
    systemctl restart "$SERVICE" || :
}

# Espera o servico firmar e, na primeira vez, o codigo de instalacao aparecer (em $code). Falha se
# ele nao estiver ativo no fim ou tiver reiniciado sozinho no meio.
wait_service() {
    ws_restarts=$(systemctl show -p NRestarts --value "$SERVICE" 2>/dev/null || :)
    ws_tries=0
    code=
    while :; do
        code=$(data_file setup-code.txt)
        if [ "$ws_tries" -ge 3 ] && { [ -n "$code" ] || [ "$FRESH" -eq 0 ]; }; then break; fi
        if [ "$ws_tries" -ge 20 ] || systemctl is-failed --quiet "$SERVICE"; then break; fi
        sleep 1
        ws_tries=$((ws_tries + 1))
    done
    systemctl is-active --quiet "$SERVICE" &&
        [ "$(systemctl show -p NRestarts --value "$SERVICE" 2>/dev/null || :)" = "$ws_restarts" ]
}

own_dir() {
    if [ -e "$1" ]; then
        [ -d "$1" ] || die "$1 existe e não é uma pasta"
        od_owner=$(stat -L -c %U "$1")
        [ "$od_owner" = "$USER_NAME" ] ||
            die "$1 já existe e pertence a $od_owner, não a $USER_NAME. Se a pasta for do deployer: sudo chown -R $USER_NAME: $1 e rode de novo; senão, escolha outra com $2."
    else
        mkdir -p "$(dirname "$1")"
        install -d -m "$3" -o "$USER_NAME" -g "$GROUP" "$1"
    fi
}

unit_text() {
    cat <<EOF
# Gerada pelo install.sh do deployer, que a reescreve ao rodar de novo.
# Ajustes que ficam: sudo systemctl edit deployer (ou variaveis em $ENV_FILE).
[Unit]
Description=Deployer
After=network-online.target
Wants=network-online.target

[Service]
User=$USER_NAME
WorkingDirectory=$DIR
EnvironmentFile=-$ENV_FILE
ExecStart=$BIN --data $DATA
Restart=on-failure

[Install]
WantedBy=multi-user.target
EOF
}

env_template() {
    cat <<'EOF'
# Variaveis do servico deployer (EnvironmentFile da unit), uma por linha: NOME=valor.
# Valem mais que o config.json e que os campos da interface. Depois de mudar:
#   sudo systemctl restart deployer
# Exemplos:
#   DEPLOYER_ADDR=127.0.0.1:8099
#   DEPLOYER_PUBLIC_URL=https://deploy.empresa.com
EOF
}

main() {
    VERSION= USER_NAME= DIR= DATA= ADDR= REPO=
    while [ $# -gt 0 ]; do
        case $1 in
        -h | --help)
            usage
            exit 0
            ;;
        --version | --user | --dir | --data | --addr | --repo)
            [ $# -ge 2 ] || die "$1 precisa de um valor"
            case $1 in
            --version) VERSION=${2#v} ;;
            --user) USER_NAME=$2 ;;
            --dir) DIR=${2%/} ;;
            --data) DATA=${2%/} ;;
            --addr) ADDR=$2 ;;
            --repo) REPO=$2 ;;
            esac
            shift 2
            ;;
        *) die "opção desconhecida: $1 (veja --help)" ;;
        esac
    done

    [ "$(uname -s)" = Linux ] || die "este script é para Linux; no Windows, veja o README"
    case $(uname -m) in
    x86_64 | amd64) ASSET=deployer-linux-x64 ;;
    *) die "não há binário do deployer para $(uname -m), só para x86_64" ;;
    esac
    [ "$(id -u)" -eq 0 ] || die "rode como root: curl -fsSL <url do install.sh> | sudo sh"
    [ -d /run/systemd/system ] || die "o serviço precisa do systemd, que não está rodando nesta máquina"
    for cmd in curl sha256sum systemctl stat install awk sed grep; do
        command -v "$cmd" >/dev/null 2>&1 || die "falta o comando $cmd"
    done

    # Reinstalacao: o que nao veio nas opcoes sai da unit existente.
    if [ -f "$UNIT" ]; then
        unit_exec=$(sed -n 's/^ExecStart=//p' "$UNIT" | tail -n 1 | tr -d '"')
        unit_exe=${unit_exec%% *}
        [ -n "$USER_NAME" ] || USER_NAME=$(sed -n 's/^User=//p' "$UNIT" | tail -n 1)
        [ -n "$DIR" ] || DIR=${unit_exe%/*}
        [ -n "$DATA" ] || DATA=$(printf '%s\n' "$unit_exec" |
            awk '{ for (i = 1; i < NF; i++) if ($i == "--data") { print $(i + 1); exit } }')
    fi
    : "${USER_NAME:=deployer}" "${DIR:=/opt/deployer}" "${DATA:=/var/lib/deployer}"

    matches '^[A-Za-z_][A-Za-z0-9._-]*$' "$USER_NAME" || die "nome de conta inválido: $USER_NAME"
    [ "$USER_NAME" = root ] || command -v runuser >/dev/null 2>&1 || die "falta o comando runuser (util-linux)"
    safe_path --dir "$DIR"
    safe_path --data "$DATA"
    case $DATA/ in "$DIR"/*) die "a pasta de dados ($DATA) não pode ficar dentro da do executável ($DIR)" ;; esac
    case $DIR/ in "$DATA"/*) die "a pasta do executável ($DIR) não pode ficar dentro da de dados ($DATA)" ;; esac
    [ -z "$VERSION" ] || version_ok "$VERSION" || die "versão inválida: $VERSION (use X.Y.Z)"
    [ -z "$ADDR" ] || matches '^[][0-9A-Za-z.:-]+:[0-9]+$' "$ADDR" ||
        die "endereço inválido: $ADDR (use IP:PORTA, ex.: 127.0.0.1:8099)"

    [ -n "$REPO" ] || REPO=$(env_get DEPLOYER_UPDATE_REPO)
    : "${REPO:=$DEFAULT_REPO}"
    matches '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$' "$REPO" || die "repositório inválido: $REPO (use dono/nome)"
    # Token novo vem do ambiente; nas reinstalacoes, do deployer.env ou do que foi salvo na aba.
    NEW_TOKEN=${GITHUB_TOKEN:-${DEPLOYER_UPDATE_TOKEN:-}}
    TOKEN=$NEW_TOKEN
    [ -n "$TOKEN" ] || TOKEN=$(env_get DEPLOYER_UPDATE_TOKEN)
    [ -n "$TOKEN" ] || TOKEN=$(data_file config.json | json_get update_token)
    [ -z "$TOKEN" ] || matches '^[A-Za-z0-9_]+$' "$TOKEN" || die "token do GitHub inválido"

    WORK=$(mktemp -d)
    STAGED=
    trap 'rm -rf "$WORK"; [ -z "$STAGED" ] || rm -f "$STAGED"' EXIT
    trap 'exit 130' INT TERM
    if [ -n "$TOKEN" ]; then
        (
            umask 077
            printf 'Authorization: Bearer %s\n' "$TOKEN" >"$WORK/auth"
        )
    fi

    if [ -n "$VERSION" ]; then
        what="a release v$VERSION"
        url=$API/repos/$REPO/releases/tags/v$VERSION
    else
        what="uma release estável"
        url=$API/repos/$REPO/releases/latest
    fi
    info "Consultando $what em $REPO..."
    status=$(github "$url" "$WORK/release.json" application/vnd.github+json)
    case $status in
    200) ;;
    000 | '') die "sem conexão com api.github.com" ;;
    401) die "o GitHub recusou o token" ;;
    403 | 429) die "o GitHub recusou a consulta (HTTP $status, provavelmente o limite por IP); tente mais tarde ou informe GITHUB_TOKEN" ;;
    404)
        [ -n "$TOKEN" ] || die "não encontrei $what em $REPO; se o repositório for privado, informe GITHUB_TOKEN"
        die "não encontrei $what em $REPO, ou o token não tem acesso a esse repositório"
        ;;
    *) die "o GitHub respondeu HTTP $status" ;;
    esac
    TAG=$(json_get tag_name <"$WORK/release.json")
    TARGET=${TAG#v}
    version_ok "$TARGET" || die "a release tem uma tag fora do formato vX.Y.Z: '$TAG'"

    if ! id -u "$USER_NAME" >/dev/null 2>&1; then
        command -v useradd >/dev/null 2>&1 || die "não achei o useradd; crie a conta $USER_NAME e rode de novo"
        if getent group "$USER_NAME" >/dev/null 2>&1; then group_opt="--gid $USER_NAME"; else group_opt=--user-group; fi
        shell=/bin/bash
        [ -x "$shell" ] || shell=/bin/sh
        # shellcheck disable=SC2086 # group_opt sao duas palavras de proposito
        useradd --system $group_opt --create-home --home-dir "/home/$USER_NAME" --shell "$shell" "$USER_NAME"
        info "Conta $USER_NAME criada (home /home/$USER_NAME): as ações dos pipelines rodam com ela."
    fi
    [ "$USER_NAME" != root ] || warn "o serviço vai rodar como root; prefira uma conta dedicada (--user)"
    GROUP=$(id -gn "$USER_NAME")
    own_dir "$DIR" --dir 755
    own_dir "$DATA" --data 700

    BIN=$DIR/deployer
    CHANGED=0
    CURRENT=
    [ ! -f "$BIN" ] || CURRENT=$(binary_version "$BIN")
    INSTALL=1
    if [ "$CURRENT" = "$TARGET" ]; then
        INSTALL=0
        info "A versão $TARGET já está em $BIN."
    elif [ -n "$CURRENT" ] && [ -z "$VERSION" ] && version_gt "$CURRENT" "$TARGET"; then
        INSTALL=0
        info "A versão instalada ($CURRENT) é mais nova que a última estável ($TARGET) e foi mantida; para trocar, use --version."
    fi

    if [ "$INSTALL" -eq 1 ]; then
        bin_url=$(asset_url "$ASSET")
        [ -n "$bin_url" ] || die "a release $TAG não tem o arquivo $ASSET"
        sums_url=$(asset_url SHA256SUMS)
        [ -n "$sums_url" ] || die "a release $TAG não tem o SHA256SUMS"
        info "Baixando $ASSET $TAG..."
        download "$sums_url" "$WORK/SHA256SUMS"
        download "$bin_url" "$WORK/$ASSET"
        expected=$(tr -d '\r' <"$WORK/SHA256SUMS" |
            awk -v n="$ASSET" '$2 == n || $2 == "*" n { print tolower($1); exit }')
        [ -n "$expected" ] || die "o SHA256SUMS da release não lista o $ASSET"
        actual=$(sha256sum "$WORK/$ASSET" | awk '{ print $1 }')
        [ "$actual" = "$expected" ] || die "o $ASSET baixado não confere com o SHA256SUMS"

        # Copia do executavel atual, para voltar se o novo nao subir.
        if [ -f "$BIN" ]; then as_service cat "$BIN" >"$WORK/deployer.old"; fi
        put_binary "$WORK/$ASSET" "$TARGET"
        CHANGED=1
        if [ -n "$CURRENT" ]; then info "Executável trocado: $CURRENT -> $TARGET."; else info "Executável $TARGET instalado em $BIN."; fi
    fi

    if [ ! -f "$ENV_FILE" ]; then
        install -d -m 755 "$ENV_DIR"
        (
            umask 077
            env_template >"$ENV_FILE"
        )
        CHANGED=1
    fi
    [ -z "$ADDR" ] || env_set DEPLOYER_ADDR "$ADDR"
    [ -z "$NEW_TOKEN" ] || env_set DEPLOYER_UPDATE_TOKEN "$NEW_TOKEN"
    [ "$REPO" = "$DEFAULT_REPO" ] || env_set DEPLOYER_UPDATE_REPO "$REPO"

    unit_text >"$WORK/unit"
    if [ ! -f "$UNIT" ] || [ "$(cat "$UNIT")" != "$(cat "$WORK/unit")" ]; then
        if [ -f "$UNIT" ]; then
            cp -p "$UNIT" "$UNIT.bak"
            info "Unit anterior guardada em $UNIT.bak."
        fi
        install -m 644 "$WORK/unit" "$UNIT"
        CHANGED=1
    fi
    systemctl daemon-reload
    systemctl enable --quiet "$SERVICE"

    FRESH=0
    [ -e "$DATA/deployer.db" ] || FRESH=1
    if [ "$CHANGED" -eq 1 ] || ! systemctl is-active --quiet "$SERVICE"; then
        info "Iniciando o serviço..."
        restart_service
    fi
    if ! wait_service; then
        journalctl -u "$SERVICE" -n 20 --no-pager >&2 || :
        [ -s "$WORK/deployer.old" ] || die "o serviço não ficou de pé; veja o log acima ou: journalctl -u $SERVICE"
        previous=${CURRENT:-anterior}
        warn "a versão $TARGET não ficou de pé; voltando para a $previous..."
        put_binary "$WORK/deployer.old"
        restart_service
        wait_service || die "a versão $previous também não subiu; veja: journalctl -u $SERVICE"
        die "a versão $TARGET não ficou de pé, e a $previous voltou a rodar; veja o log acima"
    fi

    addr=$(env_get DEPLOYER_ADDR)
    [ -n "$addr" ] || addr=$(data_file config.json | json_get addr)
    : "${addr:=0.0.0.0:8099}"
    host=${addr%:*}
    case $host in 0.0.0.0 | '[::]' | '') host=$(hostname -I 2>/dev/null | awk '{ print $1 }') ;; esac
    [ -n "$host" ] || host=$(hostname)
    case $host in *:*) case $host in \[*) ;; *) host="[$host]" ;; esac ;; esac

    info ""
    info "Deployer $(binary_version "$BIN") rodando como serviço '$SERVICE' (conta $USER_NAME)."
    info "  Endereço:    http://$host:${addr##*:}"
    info "  Executável:  $BIN"
    info "  Dados:       $DATA"
    info "  Variáveis:   $ENV_FILE"
    info "  Serviço:     systemctl status $SERVICE   |   log: journalctl -u $SERVICE -f"
    if [ -n "$code" ]; then
        info ""
        info "Primeiro acesso: abra o endereço e informe o código de instalação $code"
        info "(também em $DATA/setup-code.txt; muda a cada reinício até o administrador ser criado)."
    fi
    command -v git >/dev/null 2>&1 ||
        warn "git não encontrado; o assistente do primeiro acesso mostra como instalar."
}

main "$@"
