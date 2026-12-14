# deployer

Pipelines de deploy com interface web interativa (estilo Buddy.Works) num **único binário**:
sem Docker, sem VM, sem banco externo. As ações são scripts de shell que rodam direto na máquina.

![Execução ao vivo](docs/prints/execucao-ao-vivo.png)

## O que faz
- Pipelines com **ações em blocos** (scripts `bash`, `sh`, `pwsh` ou `cmd`), editáveis na tela: adicionar, editar, reordenar e remover.
- **Executar** pela interface com comentário e variáveis, ou automaticamente por **push** no branch do pipeline (nome, padrão como `release/*` ou lista) via webhook do GitHub, GitLab ou Gitea, ou por agendamento.
- **Pausa automática**: depois de N falhas seguidas, push e agendamento deixam de disparar o pipeline até ele voltar a dar certo ou alguém retomar.
- **Badge de status** (SVG público) para o README do repositório.
- **Atividade do projeto**: pushes recebidos (e por que não dispararam nada) e execuções, por dia.
- Tela da execução com os passos e o **log ao vivo** (stdout, stderr em vermelho, mensagens do deployer em cinza).
- **Mudanças de cada execução**: commits e arquivos alterados desde o último deploy com sucesso, com diff por arquivo
  (aba "Mudanças" do run, variáveis `DEPLOYER_*` e resumo na mensagem do Teams/Telegram).
- **Fila por pipeline** (uma execução por vez), **cancelar**, **executar novamente**, histórico numerado (#1, #2...).
- Por ação: pasta de trabalho, tempo limite e "continuar em caso de erro", e tempo limite da execução inteira por pipeline.
- **Erro ignorado**: ação que falha com "Seguir para a próxima ação" deixa a execução como **Sucesso com aviso**
  (quando o resto termina bem) e pode disparar o grupo **Ao ignorar erro**.
- Ação **Encerrar execução** para terminar o run com sucesso no meio (ex.: nada mudou ou fora da janela de manutenção).
- **Condições por ação**: arquivos alterados, variável, origem, dia da semana, faixa de hora e resultado de outra ação, combinadas com E ou OU.
- **Variáveis de ambiente** por pipeline. As secretas nunca voltam pela API e aparecem como `***` no log.
  Também do tipo **arquivo** e **chave SSH**: o conteúdo vira um arquivo temporário e a variável recebe o caminho.
- **Variável persistente**: o valor que uma ação escreve em `$DEPLOYER_ENV_FILE` fica salvo para as próximas execuções
  (ex.: contador de build), só quando o run termina com sucesso.
- **Telegram** com formato da mensagem (Markdown, MarkdownV2, HTML) e o log da falha ou da execução anexado como arquivo.
- Envio de arquivos por **SFTP** e **FTP/FTPS**, só do que mudou desde o último envio de cada destino.
- **Integrações FTP / FTPS** com teste de autenticação e de conexão de dados.
- **Projetos** agrupam os pipelines (ex.: `Loja`) e **login por usuário** com papéis administrador e membro.
- Tudo num arquivo SQLite (`data/deployer.db`).

| Pipelines | Ações | Execução |
|---|---|---|
| ![](docs/prints/inicio.png) | ![](docs/prints/pipeline.png) | ![](docs/prints/execucao.png) |

| Mudanças do run | Diff por arquivo (tema escuro) |
|---|---|
| ![](docs/prints/execucao-mudancas.png) | ![](docs/prints/execucao-diff.png) |

| Login | Editor de ação | Usuários (tema escuro) | Celular |
|---|---|---|---|
| ![](docs/prints/login.png) | ![](docs/prints/editor-teams.png) | ![](docs/prints/usuarios.png) | ![](docs/prints/membro.png) |

A interface tem **tema claro e escuro** (segue o sistema; troca pelo menu do usuário, no canto inferior esquerdo), funciona no celular,
o log tem cores ANSI, horário por linha, quebra de linha, copiar e baixar, e os modais salvam com `Ctrl+Enter` e fecham com `Esc`.

## Rodar

Num servidor Linux, um comando baixa a última release e instala o deployer como serviço (veja
[Instalação pelo script](#instalação-pelo-script)):

```bash
curl -fsSL https://raw.githubusercontent.com/deverity/deployer/master/install.sh | sudo sh
```

A partir do código-fonte:

```bash
cargo build --release
./target/release/deployer
# abre http://<maquina>:8099
```

No Windows, `build-release.bat` faz o build de produção: compila a interface com `npm ci` e gera os binários em
`target\dist` (`deployer-windows-x64.exe` e, com `cargo-zigbuild` e `zig` no PATH, `deployer-linux-x64` estático).
Use `build-release.bat win` ou `build-release.bat linux` para gerar só um deles. Para usar outra instalação do Node sem
mexer no PATH, defina `NODE_HOME` antes (ex.: `set NODE_HOME=C:\nodejs\node-v24`). Ele também gera o `SHA256SUMS` e a
assinatura que os deployers instalados exigem para se atualizar (veja [Publicar uma versão](#publicar-uma-versão)).
`deployer --version` mostra a versão do executável.

### Primeira execução (assistente)

1. Informe o código de instalação exibido no log e gravado em `data/setup-code.txt` na pasta de dados padrão.
2. Confira as ferramentas detectadas. A instalação automática exige um gerenciador compatível e permissão de administrador no Windows, ou root (direto ou via `sudo -n` sem senha) no Linux. Quando houver pacote mas faltar permissão, o assistente mostra o comando para copiar. Nos demais casos, mostra instruções de instalação manual.
3. Configure o endereço de escuta, a URL pública, o token da API, as pastas extras do PATH e os proxies confiáveis conforme necessário (o webhook é configurado depois, em cada projeto). O assistente salva os valores em `config.json` na pasta de dados.
4. Crie o administrador com usuário, nome e senha. Depois disso, o login usa usuário e senha com sessão por cookie `HttpOnly` válida por 30 dias.
5. Copie ou baixe a configuração de serviço (systemd ou tarefa agendada do Windows). Reinicie o Deployer para aplicar as alterações do servidor.

Use `deployer --data <pasta>` para escolher a pasta de dados. Ela tem precedência sobre `DEPLOYER_DATA` e sobre o padrão `./data`. O código de instalação e o `config.json` ficam na pasta selecionada.

Após a criação do administrador, os painéis de ferramentas, servidor e serviço ficam em **Administração → Máquina**.

Para os campos abaixo, uma variável de ambiente não vazia tem precedência sobre o valor do `config.json`, que tem precedência sobre o padrão. A escolha da pasta de dados segue a regra de `--data` descrita acima.

| Variável | Campo em `config.json` | Padrão | Para quê |
|---|---|---|---|
| `DEPLOYER_ADDR` | `addr` | `0.0.0.0:8099` | endereço e porta |
| `DEPLOYER_DATA` | — | `./data` | pasta do banco e dos arquivos de configuração (fica só para o usuário do deployer; veja abaixo) |
| `DEPLOYER_TOKEN` | `token` | (nenhum) | token de **automação** da API (`Authorization: Bearer <token>`) com acesso de administrador |
| `DEPLOYER_PUBLIC_URL` | `public_url` | (nenhum) | endereço público da interface, usado nos links das notificações (`DEPLOYER_RUN_URL`) e na URL do webhook de cada projeto; o `#/...` copiado da barra do navegador e a barra no fim são removidos. Um endereço com `https://` ativa o atributo `Secure` do cookie de sessão |
| — | `extra_path` | `[]` | pastas acrescentadas no início do PATH ao iniciar |
| `DEPLOYER_TRUSTED_PROXIES` | `trusted_proxies` | `[]` | IPs ou faixas CIDR do proxy reverso na frente do deployer (na variável, separados por vírgula: `127.0.0.1,10.0.0.0/8`). Só de quem está na lista o `X-Forwarded-For` vale para o limite de tentativas de login; veja [Atrás de proxy reverso (HTTPS)](#atrás-de-proxy-reverso-https) |

Os comandos rodam com o usuário que iniciou o deployer, com as permissões dele (inclusive `sudo -n`, se o sudoers permitir).

A pasta de dados guarda em texto puro as senhas das integrações, as chaves SSH e as variáveis secretas. Ao iniciar, o
deployer deixa a pasta só para o usuário que o executa: no Linux, a pasta fica com `700` e o `deployer.db` (com `-wal` e
`-shm`) com `600`, com aviso no log quando estavam mais abertos; no Windows, a pasta perde a herança e fica só para esse
usuário, `SYSTEM` e Administradores, e os arquivos dentro dela herdam essa permissão.

### Atrás de proxy reverso (HTTPS)

O deployer não termina TLS: para HTTPS, coloque um proxy reverso (nginx, IIS, Caddy) na frente e deixe o deployer
escutando só localmente (`DEPLOYER_ADDR=127.0.0.1:8099`). Depois:

- `public_url` com `https://` (ex.: `https://deploy.empresa.com`): ativa o atributo `Secure` do cookie de sessão e vale
  como origem aceita mesmo que o proxy troque o `Host` pelo endereço interno.
- `trusted_proxies` com o IP do proxy (ex.: `127.0.0.1`): sem isso, todo mundo chega com o IP do proxy e as falhas de
  login de uma pessoa bloqueiam o login das outras. Com ele, vale a entrada mais à direita do `X-Forwarded-For` que não
  seja um proxy da lista. Não ponha na lista endereços por onde chegam clientes direto: eles poderiam forjar o cabeçalho.

```nginx
server {
    listen 443 ssl;
    server_name deploy.empresa.com;
    ssl_certificate     /etc/ssl/deploy.empresa.com.pem;
    ssl_certificate_key /etc/ssl/deploy.empresa.com.key;

    location / {
        proxy_pass http://127.0.0.1:8099;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        # Tempo real (SSE em /api/events): sem buffer e conexão longa.
        proxy_buffering off;
        proxy_read_timeout 1h;
    }
}
```

## Usuários e projetos
- **Administrador**: faz tudo (usuários, projetos, criar/editar/apagar pipelines e executar).
- **Membro**: só vê os projetos em que foi incluído. Em cada pipeline, o nível **Executar** (`run`, padrão) permite ver,
  executar, cancelar, executar novamente e aprovar/rejeitar; **Só ver** (`view`) permite consultar pipeline, execuções,
  logs, mudanças e valores; **Sem acesso** (`none`) oculta o pipeline e suas execuções. O administrador sempre tem
  **Gerenciar** (`manage`), independentemente da configuração. A exceção individual de um membro vence o nível padrão
  do pipeline; quem não tem exceção segue esse padrão. Fora do projeto ou com `none`, a API responde 404.
  Quem não gerencia o pipeline recebe as ações sem as credenciais escritas nelas (token do Telegram, URL do
  Teams/Slack/Discord/Telegram, usuário e senha ou parâmetros como `?token=` na URL do webhook e cabeçalhos como
  `Authorization` e `X-Api-Key`), com a mesma redação da exportação; o administrador continua vendo tudo.
  Ao tirar alguém dos membros do projeto, as exceções dessa pessoa nos pipelines do projeto são apagadas (se voltar,
  segue o nível padrão). Ao mudar um pipeline de projeto, ficam só as exceções de quem era membro do projeto antigo e
  é membro do novo.
  Não é possível apagar a si mesmo nem deixar o sistema sem administrador ativo.
- **Projeto**: nome (obrigatório), descrição, membros, o campo **repo** (ex.: `minha-org/loja`) e o **webhook** próprio
  (URL e segredo). No `PUT /api/projects/{id}`, `description`, `repo`, `members` e `env` ausentes mantêm o valor salvo
  (`repo` `null` ou vazio apaga).
  Com `repo` preenchido, o webhook do projeto só aceita pushes cujo `repository.full_name` seja igual (sem diferenciar
  maiúsculas); **repo vazio = qualquer repositório**.
- **Migração automática**: ao abrir um banco da versão anterior, os pipelines existentes vão para o projeto **Geral**.
  Se o banco ainda não tiver usuários, o assistente usa o código de instalação para cadastrar o administrador.
- **Login**: depois de 5 senhas erradas em 5 minutos para o mesmo usuário e o mesmo IP, aquele IP recebe `429` até a janela
  passar (outros IPs continuam entrando). Acima de 50 falhas na janela, de qualquer IP, o usuário também é freado, e
  um IP com 30 falhas na janela, somando todos os usuários, recebe `429` em qualquer usuário. Os limites valem igual para
  usuários que existem e que não existem, então o `429` não revela quem tem conta; a resposta de erro leva ~1 s nos dois
  casos. No IPv6, o IP conta pela rede `/64`. Atrás de proxy reverso, configure `trusted_proxies` (senão todos dividem o
  IP do proxy). Quando o administrador redefine a senha de alguém, as sessões abertas dessa pessoa são encerradas.
- **Origem das requisições**: em `/api`, `POST`, `PUT`, `PATCH` e `DELETE` vindos de outra origem (outro site, outra porta
  ou outro subdomínio) recebem `403`. Vale o `Sec-Fetch-Site` do navegador; sem ele, o `Origin` precisa bater com o
  `Host` ou com a `public_url`. Requisições sem esses cabeçalhos (curl, automação com `Bearer`) passam. Webhook e badge
  ficam fora dessa checagem. Toda resposta leva `X-Frame-Options: DENY`, `Content-Security-Policy: frame-ancestors 'none'`
  (o badge mantém a própria), `X-Content-Type-Options: nosniff` e `Referrer-Policy: same-origin`.

Rotas novas (resumo): `GET /api/auth/status`, `POST /api/auth/setup|login|logout|password`, `GET|POST /api/users`,
`PUT|DELETE /api/users/{id}`, `GET|POST /api/projects`, `GET|PUT|DELETE /api/projects/{id}` (apagar exige projeto sem pipelines),
`GET /api/pipelines?project={id}`. `POST /api/pipelines` agora exige `project_id` de um projeto existente.
Administradores consultam e substituem as permissões por pipeline em `GET|PUT /api/pipelines/{id}/permissions`;
o corpo do PUT é `{"member_access":"run|view|none","overrides":[{"user_id":N,"level":"run|view|none"}]}`.
As respostas de pipeline incluem `access` (`manage`, `run` ou `view`) para o usuário logado; `access` não é gravado
nem aceito como configuração do pipeline.

Integrações: `GET|POST /api/integrations`, `GET|PUT|DELETE /api/integrations/{id}`,
`POST /api/integrations/test` (rascunho) e `POST /api/integrations/{id}/test` (salva).
Execuções: `POST /api/runs/{id}/approve` e `GET /api/runs/{id}/values`.
Para automação: `curl -H "Authorization: Bearer $DEPLOYER_TOKEN" http://<maquina>:8099/api/projects`.

## Webhook de push (GitHub, GitLab, Gitea)
Cada projeto tem o próprio webhook, com URL e segredo próprios. A mesma URL serve para GitHub, GitLab e Gitea (e os
compatíveis Forgejo e Gogs): o deployer reconhece o provedor pelos cabeçalhos da entrega. Em
**Configurações do projeto → Webhook**:

1. Clique em **Gerar**, copie o segredo e salve o projeto (depois de salvo, o segredo não é mostrado de novo).
2. Copie a **URL do webhook**: `http://<maquina>:8099/hooks/<chave>` (usa a URL pública do servidor). A chave tem
   32 caracteres hexadecimais aleatórios, é gerada pelo servidor ao criar o projeto e só aparece para administradores,
   para que ninguém descubra a URL contando ids.
3. Cadastre o webhook no repositório (a aba mostra o passo a passo de cada provedor):

| Provedor | Onde | Campos |
|---|---|---|
| GitHub | Settings → Webhooks → Add webhook | *Payload URL*, *Content type* `application/json`, *Secret*, *Just the push event* |
| GitLab | Settings → Webhooks → Add new webhook | *URL*, *Secret token*, *Push events* |
| Gitea / Forgejo | Configurações → Webhooks → Adicionar webhook → Gitea | *URL de destino*, `POST`, `application/json`, *Segredo*, evento *Push* |

Como cada um autentica: GitHub, Gitea, Forgejo e Gogs assinam o corpo com HMAC-SHA256 (`X-Hub-Signature-256`,
`X-Gitea-Signature`, `X-Forgejo-Signature` ou `X-Gogs-Signature`); o GitLab manda o próprio segredo em `X-Gitlab-Token`,
por isso use HTTPS na URL pública.

Cada push dispara os pipelines **desse projeto** com gatilho "Ao fazer push" cujo branch casa com o branch do push
(nome exato ou padrão, veja Configurações do pipeline). Push de tag e push que
apaga o branch não disparam nada, e eventos que não são push (como o `ping` do GitHub ao criar o webhook) respondem
`200` sem executar. O branch do push vira `DEPLOYER_BRANCH` e entra em scripts, por isso só são aceitos nomes com
letras ASCII, números, `.`, `_`, `/` e `-` (sem `-` no início, `..`, `//`, `/` no fim, e até 255 caracteres); um push
de branch fora disso não dispara nada. Respostas: `404` para chave desconhecida ou fora do formato (antes de ler o corpo),
`403` quando o projeto não tem segredo (webhook desligado), `401` com assinatura ou token inválido, `400` quando o
projeto define `repo` e o push vem de outro repositório ou quando o nome do branch tem caracteres não permitidos
(aparece como falha nas entregas do provedor) e `200` com as execuções criadas.

Cada entrega autenticada aparece na aba **Atividade** do projeto, inclusive o motivo quando nada foi disparado.

## Atividade do projeto
A aba **Atividade** da tela do projeto mostra, por dia, os pushes recebidos pelo webhook (repositório, branch ou
tag, commit, autor e o resultado: os pipelines disparados, com link para a execução, ou o motivo de ter sido
ignorado — outro repositório, tag, branch apagado, branch com caracteres não permitidos, nenhum pipeline do branch,
pipeline desligado ou pausado) e as
execuções dos pipelines do projeto (origem, branch, início, fim, duração e status). Só entram pushes que passaram
pela autenticação do segredo; chamadas com chave, assinatura ou token inválidos não ficam registradas. Membros
veem apenas as execuções e os pushes dos pipelines a que têm acesso. Ficam guardados os 1000 registros mais
recentes de cada projeto. API: `GET /api/projects/{id}/activity?before=&limit=&kind=push|run`.

## Configurações do pipeline

- **Branch** aceita um nome (`develop`), um padrão (`release/*` casa com `release/1.0` em um nível; `feature/**`
  casa em qualquer profundidade) ou vários separados por vírgula (`main, hotfix/*`). Com padrão, o push de qualquer
  branch que case dispara o pipeline e `DEPLOYER_BRANCH` recebe o branch real. **Executar** pede o branch,
  **Rodar de novo** repete o branch da execução original se ainda casar com o padrão, e o agendamento exige
  branch fixo. A vírgula separa a lista. Um pipeline antigo com vírgula no nome do branch (o git permite) passa
  a ser tratado como lista. Nomes de branch (no campo, no push, no Executar e no Rodar de novo) só aceitam letras
  ASCII, números, `.`, `_`, `/` e `-`, mais os coringas `*`, `?`, `[`, `]` e `!` nos padrões do pipeline. Um
  pipeline de branch fixo salvo antes com outro caractere precisa ter o branch corrigido para **Executar** e
  **Rodar de novo**.
- **Link do site** (`site_url`) aceita endereços `http://` e `https://`. O botão **Abrir site** leva a esse endereço,
  disponível nas ações como `DEPLOYER_SITE_URL`.
- **Agendamento** (aba **Execução** das configurações) tem um editor sem cron: **A cada X minutos**, **A cada X horas**,
  **Todo dia**, **Em dias da semana** (com atalhos para dias úteis e fim de semana) ou **Todo mês**, escolhendo o horário.
  A tela traduz a regra em português (ex.: "De segunda a sexta às 08:00"), lista as próximas execuções no horário do
  servidor com o fuso (ex.: `UTC-03:00`) e, se o seu navegador estiver em outro fuso, também no seu horário. O modo
  **Avançado (cron)** aceita a expressão de cinco campos (minuto, hora, dia do mês, mês e dia da semana), por exemplo
  `*/15 8-18 * * 1-5`. A regra vale sempre na hora local do servidor. A tela do pipeline mostra a regra e a
  **Próxima execução**, e a lista do projeto marca os pipelines agendados. O agendador confere a cada
  cerca de 20 segundos, com no máximo um disparo por pipeline a cada verificação, e só dispara se a fila do pipeline
  estiver vazia. Horários perdidos enquanto o servidor está parado ou após mais de cinco minutos sem verificar
  (por exemplo, com a máquina em suspensão) não são recuperados. Se o relógio do servidor voltar (acerto do NTP), os
  horários já disparados não disparam de novo; um recuo de mais de uma hora é tratado como acerto de hora e a contagem
  recomeça do horário atual. O gatilho é `schedule`, disparado por **Agendamento**.
- **Exigir comentário ao executar** torna o comentário obrigatório nos disparos manuais, inclusive pela API e no
  **Rodar de novo**: se a execução original não tem comentário, a tela pede um (pela API, envie `{"comment": "..."}` em
  `POST /api/runs/{id}/retry`; sem ele a resposta é `409`).
- **Fila esperta** (`skip_queued`) vem ligada nos pipelines novos e desligada nos antigos. Quando um push ou agendamento
  entra na fila, os runs anteriores de push ou agendamento **do mesmo branch** do pipeline que ainda não começaram ficam como **Pulado**.
  Execuções manuais e novas tentativas ficam fora dessa regra. O agendador ainda exige fila vazia para disparar.
- **Tempo limite da execução** (`timeout_secs`, de 1 a 604800 segundos; `0` ou vazio remove) limita o run
  inteiro, além do tempo limite de cada ação. O relógio começa quando o run sai da fila e pausa enquanto o run
  espera uma decisão de aprovação (o grupo **Aguardando aprovação** conta). Ao estourar, a ação em andamento é
  interrompida como no cancelamento, o passo fica como falhou com o motivo no log, as ações seguintes do grupo
  são puladas e o run falha. Se o estouro for em **Ao executar**, **Em caso de falha** roda em seguida. Em
  **Em caso de sucesso**, **Voltou ao normal** e **Ao ignorar erro**, o run falha sem rodar **Em caso de
  falha**. **Em caso de falha** e **Ao cancelar** nunca são limitados (o relógio para antes deles). A tela da
  execução mostra o aviso, `DEPLOYER_TIMED_OUT` vale `true` e a mensagem padrão das notificações informa o
  motivo. Comandos `git` que o Deployer roda entre as ações (cálculo das Mudanças) não são interrompidos no
  meio: nesse caso o estouro aparece alguns segundos depois.
- **Pipeline desligado** é ignorado pelo webhook e pelo agendador. **Executar** e **Rodar de novo** retornam HTTP `409`
  pela API enquanto o pipeline estiver desligado.
- **Pausar após falhas** (`pause_after_failures`, 0 a 100, 0 desliga, padrão 0) suspende push e agendamento depois de
  tantas execuções seguidas com falha, de qualquer origem. Execuções canceladas e puladas mantêm a contagem.
  Enquanto o pipeline estiver ligado, **Executar** e **Rodar de novo** continuam funcionando. O aviso na tela do
  pipeline oferece **Retomar** a administradores (`POST /api/pipelines/{id}/resume`). Retomar ou concluir uma
  execução com sucesso zera a contagem e libera o disparo automático. O webhook e o agendador consultam a pausa
  antes de criar a execução. Execuções automáticas que já estavam na fila continuam e podem retomar o pipeline
  ao terminar com sucesso. Os pushes ignorados durante a pausa não são reexecutados. A pausa aparece na tela e
  não envia uma notificação própria. Alterar o limite vale para a próxima falha. Use **Retomar** para liberar um
  pipeline já pausado mesmo com o limite em 0.

Ao reiniciar o servidor, os runs que estavam na fila ficam cancelados. Os que estavam rodando ou aguardando aprovação
ficam com status de falha.

Um erro interno do Deployer no meio do run (banco de dados, disco cheio) também termina o run com falha: o passo
que rodava fica como falhou, com `Erro interno do deployer: …` no log, os passos na fila ficam pulados e **Em caso de
falha** roda uma vez, como melhor esforço (se ele também der erro, o erro vai só para o log do servidor). Isso não
acontece se o run estava sendo cancelado ou se **Em caso de falha** já tinha começado.

## Badge de status

Em **Configurações do pipeline → Badge**, administradores copiam o endereço de uma imagem SVG com o resultado da
última execução (`sucesso`, `falhou`, `executando`, `aguardando aprovação`, `na fila`, `cancelado`,
`sem execuções`; pipeline desligado ou pausado aparece assim) e um trecho Markdown para o README do repositório:
`![Deploy](https://deploy.exemplo.com/badges/<chave>.svg)`. A chave tem 32 caracteres hexadecimais aleatórios;
**Gerar nova chave** invalida o endereço anterior. Em pipeline com branch padrão, `?branch=release/1.2` mostra só
as execuções desse branch. A imagem é pública (sem login) e vai com cabeçalhos para não ficar em cache.
Execuções puladas pela fila esperta não contam; execução com erro ignorado aparece como `sucesso com aviso`.

## Variáveis de projeto e globais

Além das variáveis do pipeline, há variáveis do **projeto** (no cadastro do projeto) e **globais**
(**Administração → Variáveis globais**). Os pipelines herdam todas. Com o mesmo nome (sem diferenciar maiúsculas),
vale a mais específica: **valor do run** (Executar com opções) > **pipeline** > **projeto** > **global**.
As regras de nome e de segredo são as mesmas do pipeline. Só administradores editam.

A aba **Valores** do run mostra a origem de cada variável (Global, Projeto, Pipeline, Execução, Deployer, Ação).
Pela API: `GET|PUT /api/settings/env` (cada item de `env` tem `key`, `value`, `secret` e os campos opcionais
`kind` e `file_mode`) e o campo `env` de
`PUT /api/projects/{id}` (sem `env`, as variáveis salvas ficam como estão).

### Arquivo e chave SSH

Os tipos **Texto**, **Arquivo** e **Chave SSH** estão disponíveis nos três escopos. Para Arquivo e Chave SSH, o
Deployer grava o conteúdo em `<temp>/deployer-run-…/vars/<NOME>` e a variável recebe o caminho absoluto. A aba
**Valores** mostra esse caminho, e **Executar com opções** só permite alterar variáveis de texto do pipeline.

Arquivos aceitam texto UTF-8 de até 256 KB, e chaves SSH têm limite de 16 KB. Chave SSH é sempre secreta e é
gravada com quebra de linha final quando preenchida. Ao salvar, o Deployer confere o formato do envelope
PEM/OpenSSH. Para usar uma chave com senha em execução não interativa, use um agente SSH.

No Unix a permissão padrão é `600`. O campo **Permissão** aceita modo octal com leitura pelo dono. Uma chave
SSH precisa de permissão exclusiva do dono, como `600` ou `400`. No Windows, vale a permissão herdada da pasta
temporária da conta que roda o serviço. O Deployer não aplica nem confere ACLs. Se o OpenSSH recusar a chave
por permissão, rode o serviço com um usuário próprio.

Não imprima o conteúdo de um arquivo secreto. Use o caminho. O log mascara o conteúdo inteiro e as linhas com
16 bytes ou mais, e linhas curtas podem aparecer. Os arquivos são apagados ao fim da execução, inclusive em
falhas e cancelamentos. Se o processo do Deployer for morto à força, eles podem ficar na pasta temporária.

Use o caminho em ações **Shell**, na máquina do Deployer:

```bash
ssh -i "$DEPLOY_KEY" -o StrictHostKeyChecking=accept-new deploy@loja.exemplo.com 'uptime'
cp "$ENV_PRODUCAO" .env
```

Nas ações SSH o caminho exportado continua local à máquina do Deployer. SFTP e Copiar arquivos exigem uma pasta
de origem dentro da pasta do pipeline. Referências como `${DEPLOY_KEY}` nos campos das ações expandem para o caminho,
e condições de variável comparam esse caminho. Escrever `DEPLOY_KEY=outro` em `$DEPLOYER_ENV_FILE` redefine a
variável como texto para os próximos passos. O arquivo permanece até o fim da execução.

## Exportar e importar pipeline

Na tela do pipeline, **Exportar** baixa um JSON (`format: "deployer-pipeline"`, `version: 1`) com a configuração e as
ações. O arquivo inclui o limite de falhas seguidas. O pipeline importado começa sem pausa.
Valores de variáveis secretas e credenciais escritas direto nas ações (token, URL de webhook do chat, cabeçalhos
de autenticação) saem **vazios**, listados em `redacted`. Integrações vão como referência de tipo e nome.
A opção `persistent` das variáveis vai no arquivo, com o valor atual (vazio se a variável for secreta), assim como
`editable` (**Pode ser alterada ao executar**); a versão
(`persist_rev`) e a data da última gravação (`persisted_at`) não vão, e a importação cria a variável sem elas.

Na tela do projeto, **Importar pipeline** aceita o arquivo ou o JSON colado e mostra uma prévia. As integrações são
religadas pelo tipo e nome entre as visíveis no projeto. O que não for encontrado, e cada valor limpo na exportação,
vira um aviso para preencher. Pipeline com gatilho por push ou agendamento é importado **desligado**, para ser revisado
antes de rodar. API: `GET /api/pipelines/{id}/export` e `POST /api/pipelines/import`
(`{"project_id", "name" opcional, "document"}`), ambos só para administradores.

## Executar com opções

Na tela do pipeline, use **Executar com opções**. O comentário tem até 500 caracteres e fica disponível como `DEPLOYER_RUN_COMMENT`.
Ele aceita quebra de linha e tabulação; `\r` solto, escapes ANSI e outros caracteres de controle são recusados (CRLF
vira LF). Você pode mudar até 20 variáveis só para aquele run, com até 4 KB (4096 bytes) por valor. Use nomes já
cadastrados no pipeline como variáveis de texto não secretas e deixe os nomes `DEPLOYER_*` para o Deployer. Só
variáveis do **pipeline** podem ser trocadas (as do projeto e as globais não).

Quem pode trocar o quê:

- **Administrador** (nível Gerenciar): qualquer variável de texto não secreta do pipeline.
- **Membro com nível Executar**: só as variáveis marcadas como **Pode ser alterada ao executar** (`"editable": true`
  na API) nas variáveis do pipeline; as outras nem aparecem no modal, e a API responde `400` no campo `vars.N.key`.
  A marca só vale para texto que não é segredo: em arquivo, chave SSH, segredo e nas variáveis do projeto ou globais,
  a API a remove ao salvar. Marque só o que pode mudar sem risco: uma variável que define URL de webhook, destino de
  cópia ou envio, condição de aprovação ou que entra em comandos deixa o membro mudar o que o pipeline faz.

A ordem de precedência é pipeline → run → ação, com o último valor prevalecendo. A aba **Valores** mostra a origem
`run` para as variáveis do run. **Rodar de novo** herda o comentário e valida as variáveis da execução original
com a configuração atual do pipeline e o acesso de quem pede: um membro não repete uma execução que trocou variável
que hoje não é alterável (por exemplo, uma execução com opções de um administrador). Nesse caso, e quando uma
variável deixou de existir ou virou segredo, a resposta é `400` pedindo **Executar com opções**.

Quando o branch do pipeline é um padrão, informe o branch no campo **Branch**, com sugestões dos últimos branches
executados. Pela API, envie `branch`.

Pela API, `POST /api/pipelines/{id}/run` aceita um corpo JSON opcional com `branch`, `comment` e `vars`
(lista de pares `key` e `value`). Envie o comentário se o pipeline o exigir. No exemplo, o pipeline `42`
aceita `release/*` e já tem a variável `VERSAO` cadastrada.

```bash
curl 'http://localhost:8099/api/pipelines/42/run' \
  -H 'Authorization: Bearer <token>' \
  -H 'Content-Type: application/json' \
  --data '{"branch":"release/1.2","comment":"Publicar a versão 1.2.3","vars":[{"key":"VERSAO","value":"1.2.3"}]}'
```

## Modelo Deploy CakePHP

Ao criar um pipeline, selecione **Deploy CakePHP** para preencher estas ações em `bash` para CakePHP 4:

1. **Baixar código (git)** faz `git fetch --prune` de `refs/heads/<branch>` da execução, roda `git reset --hard` para
   `refs/remotes/origin/<branch>` e mostra o último commit. Se preenchido, o `GIT_TOKEN` vai como cabeçalho de
   autorização pelo ambiente do git (`GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_0`/`GIT_CONFIG_VALUE_0`, git 2.31 ou mais
   novo): não aparece na linha de comando (`ps`) nem fica gravado em `.git/config`.
2. **Dependências (composer)** roda `composer install --no-dev --optimize-autoloader --no-interaction` quando muda
   `composer.json` ou `composer.lock`.
3. **Migrations** roda `bin/cake migrations migrate` quando há mudanças em `config/Migrations/**`.
4. **Limpar cache** limpa os caches do CakePHP e limpa e reconstrói o cache de esquema.
5. **Permissões** roda `chmod -R u+rwX,g+rwX tmp logs`.

Em **Configurações**, aponte a pasta de trabalho para a pasta do site no servidor, onde está o `.git`. Preencha a
variável secreta `GIT_TOKEN` se o repositório exigir autenticação. O modelo é para servidor Linux com `bash`, `git`,
`composer` e `chmod`. Os avisos de falha (só na primeira falha) e de recuperação no Teams vêm desligados. Para usá-los,
configure o webhook e ligue as ações.

## Ações em caso de falha/sucesso e notificações
Além de **Ao executar**, o pipeline tem estes grupos:

- **Em caso de falha** (`on_failure`) roda se o grupo principal falhar. Marque **Avisar só na primeira falha**
  (`only_first_failure`) em uma ação para pulá-la quando o último run anterior com status de sucesso ou falha também
  tiver falhado.
- **Em caso de sucesso** (`on_success`) roda se o grupo principal terminar com sucesso.
- **Voltou ao normal** (`on_recovery`) roda depois de **Em caso de sucesso** terminar com sucesso, se o último
  run anterior do mesmo pipeline com status de sucesso ou falha tiver falhado. Cancelados ficam fora da comparação.
- **Ao ignorar erro** (`on_suppressed`) roda no fim, depois de **Em caso de sucesso** e **Voltou ao normal**,
  quando o run terminou com sucesso mas alguma ação falhou com **Seguir para a próxima ação**
  (`continue_on_error`). O passo fica como **Erro ignorado** e o run aparece como **Sucesso com aviso**
  nas listas e na tela da execução. Se o run falhar ou for cancelado, o grupo não roda e seus passos ficam
  pulados. O grupo roda uma vez só, com `DEPLOYER_STATUS=success`. Uma falha sem **Seguir para a próxima ação**
  dentro do grupo deixa o run como falhou; um erro ignorado dentro dele só marca o passo.
- **Ao cancelar** (`on_cancel`) roda quando um run que já começou é cancelado, inclusive por rejeição ou tempo limite
  da aprovação. Cancelar de novo durante esse grupo interrompe seus passos e mantém o status cancelado.
- **Aguardando aprovação** (`on_waiting`) roda antes de esperar pela primeira decisão de aprovação do run. Use para
  avisar a equipe; as variáveis `DEPLOYER_APPROVAL_QUESTION` (pergunta expandida) e `DEPLOYER_APPROVAL_STEP`
  (nome da ação de aprovação) ficam disponíveis, além de `DEPLOYER_RUN_URL`.

Os passos são numerados em sequência (principal, falha, sucesso, recuperação, cancelamento, aguardando aprovação, ao ignorar erro).
Os passos dos grupos que não se aplicam ficam como `skipped`.
Se **Em caso de sucesso** ou **Voltou ao normal** falhar, nenhum grupo de aviso roda. Nesse ponto, **Em caso
de falha** já foi pulado e a falha impede **Ao ignorar erro** de rodar.

Tipos de ação de notificação:
- **Teams**: POST de um Adaptive Card 1.4 na `url` do webhook (conector ou Workflows).
- **Telegram**: `POST <url ou https://api.telegram.org>/bot<token>/sendMessage` com `chat_id`. Em `params`, `parse_mode` (`markdown`, `markdown_v2` ou `html`; vazio = texto puro) e `attach_log` (`failed_step` ou `run`) para mandar o log como arquivo `.txt` por `sendDocument`.
- **Discord** e **Slack**: POST no webhook do canal.
- **E-mail**: envio por uma integração SMTP.

`script` é o texto da mensagem; vazio usa a mensagem padrão (pipeline, número, status, passo que falhou, commit, link).
Quando houver passos com erro ignorado, a mensagem padrão inclui a linha **Erro ignorado em**.
Quando o tempo limite da execução estourar, ela inclui a linha **Motivo: tempo limite da execucao esgotado**.
Em `script`, `url`, `token` e `chat_id`, `${VAR}` é trocado pelas variáveis do pipeline e pelas `DEPLOYER_*`.
Na `url` (Teams, Telegram, Discord e Slack), uma `${VAR}` inexistente ou vazia faz o passo falhar sem enviar nada,
em vez de a mensagem cair na URL da integração.
No Telegram com integração e sem token próprio na ação, a `url` da ação precisa ficar no mesmo servidor (esquema, host
e porta) da API da integração (ou de `https://api.telegram.org`): o token guardado não vai para outro lugar.
Guarde a URL do Teams e o token do Telegram em variável **secreta** e use `${NOME}`: o valor é mascarado nos logs.
Segredos com 8 caracteres ou mais também são mascarados nas formas codificadas do valor inteiro: URL-encoded
(percent-encoding, inclusive `+` no lugar do espaço), escape JSON (inclusive `\/` e `\uXXXX`) e base64. Um segredo
quebrado por códigos de cor (ANSI) ou só parte dele dentro de outro texto codificado não é coberto.

No Telegram com formato (Markdown, MarkdownV2 ou HTML), a mensagem padrão e os valores de `${VAR}` são escapados para o
formato escolhido; o texto escrito na ação vai como está (você escreve no formato). O escape vale para texto comum: não use
`${VAR}` dentro de código, do endereço de links ou de atributos HTML. Com `attach_log`, o log vai logo depois da mensagem:
`failed_step` anexa o passo que fez o grupo principal falhar (só existe quando o grupo principal falhou) e `run` anexa a
execução inteira, sem o próprio passo do Telegram. Os segredos são mascarados e o limite é 1 MiB: se passar, fica o final do
log. Mensagens acima de 4096 caracteres (limite do Telegram): a padrão é cortada; uma escrita com formato faz o passo falhar
sem enviar. Exemplo de mensagem em HTML: `<b>Deploy da Loja</b> #${DEPLOYER_RUN_NUMBER}: ${DEPLOYER_STATUS}`.

Variáveis automáticas (também nos scripts shell): `DEPLOYER_PIPELINE`, `DEPLOYER_PIPELINE_ID`, `DEPLOYER_RUN_ID`,
`DEPLOYER_RUN_NUMBER`, `DEPLOYER_BRANCH` (branch real da execução), `DEPLOYER_TRIGGER` (`manual`, `push`, `schedule` ou `retry`),
`DEPLOYER_TRIGGERED_BY`, `DEPLOYER_COMMIT`, `DEPLOYER_COMMIT_MESSAGE`, `DEPLOYER_STATUS`, `DEPLOYER_FAILED_STEP`,
`DEPLOYER_SUPPRESSED_STEPS` (nomes das ações com erro ignorado, separados por vírgula),
`DEPLOYER_EXIT_STEP` (nome da ação **Encerrar execução** que terminou o run; vazio nos outros),
`DEPLOYER_TIMED_OUT` (`true` quando o tempo limite da execução estourou; vazio nos outros),
`DEPLOYER_RUN_COMMENT`, `DEPLOYER_SITE_URL` e `DEPLOYER_RUN_URL`
(`DEPLOYER_PUBLIC_URL` + `/#/runs/<id>`; defina `DEPLOYER_PUBLIC_URL` com o endereço que a equipe acessa).

## Integrações
No menu **Integrações**, administradores cadastram servidores e canais e podem usar **Testar conexão**.
A integração pode ser global (todos os projetos) ou de um projeto. Na ação, selecione a integração compatível
(`integration_id`), global ou do mesmo projeto do pipeline.

| Tipo | Configuração (`settings`) | Segredos (`secrets`) |
|---|---|---|
| `ssh` | `host`, `username`, `port` (22 por padrão), `host_key` (impressão digital opcional) | `password` e/ou `private_key` (PEM/OpenSSH), `passphrase` se a chave exigir |
| `ftp` | `host`, `username`, `port` (21 por padrão; 990 com `tls` `implicit`), `tls` (`explicit` por padrão, `implicit` ou `none`), `verify_cert` (`true` por padrão), `mode` (`passive` por padrão ou `active`), `timeout_secs` (30 por padrão, de 1 a 600) | `password` |
| `smtp` | `host`, `from`, `username` se houver autenticação, `port` (587 por padrão, 465 com `tls` direto), `tls` (`starttls`, `tls` ou `none`) | `password` se houver autenticação |
| `teams` | — | `url` do webhook do canal |
| `telegram` | `chat_id`, `api_url` opcional | `token` do bot |
| `discord` | — | `url` do webhook do canal |
| `slack` | — | `url` do incoming webhook |
| `webhook` | `base_url`, `headers` opcionais (um `Nome: valor` por linha) | `auth_header` opcional (valor completo de `Authorization`) |

A API devolve os segredos mascarados como `********`; mandar a máscara (ou omitir a chave) na edição mantém o valor
guardado, e `""` apaga. O segredo guardado só volta para o mesmo destino: trocar o `kind`, ou mudar `host`, `port`
(com o padrão aplicado), `username`, a origem de `base_url`/`api_url`, desligar o TLS (`tls` `none`) ou, no FTP, a
verificação do certificado sem digitar o segredo de novo responde 400 apontando o campo do segredo (ou `kind`).
A mesma regra vale para **Testar conexão** de uma integração salva. A exclusão é bloqueada enquanto uma ação usar a
integração.

No SSH, a chave do servidor (`host_key`) é conferida antes de qualquer credencial ir ao servidor. Com `host_key`
vazia, a primeira execução SSH ou SFTP grava a impressão digital **depois** de autenticar (senha errada não grava
nada); os acessos seguintes conferem a chave e recusam divergências. **Testar conexão** sem `host_key` faz só o
handshake e mostra a impressão digital, sem mandar senha nem chave: confira-a com o administrador do servidor e
clique em **Confiar nesta chave**, que preenche o campo e repete o teste já com login. Na edição, `host_key` vazia
mantém a chave guardada; para voltar a gravar a do primeiro acesso, use **Esquecer chave** (na API,
`"forget_host_key": true` no corpo do `PUT` ou do teste).

No SMTP com `tls` `none` e usuário, o log da ação e o resultado do teste avisam que o usuário, a senha e o e-mail
trafegam em texto puro.

No FTP, `explicit` pede `AUTH TLS` antes do login e `implicit` abre a conexão já em TLS; com `none`, a senha e os
arquivos trafegam sem criptografia. Com `verify_cert` ligado, o certificado é conferido pelos certificados
confiáveis do sistema; desligue só para certificado autoassinado. No modo passivo, a conexão de dados vai sempre
para o endereço do servidor (o IP informado pelo `PASV` é ignorado, o que resolve servidor atrás de NAT).
`timeout_secs` é o tempo máximo de cada etapa (conexão, login, cada comando, cada bloco enviado e cada
listagem), e não um tempo sem resposta: uma listagem longa que passe do limite falha mesmo recebendo dados. O
`AUTH TLS` com o handshake, o `PBSZ` e o `PROT` do modo explícito contam como uma etapa só, assim como o handshake
e a saudação do modo implícito. O teste mostra o modo de segurança e a pasta inicial do usuário e abre uma conexão
de dados (lista a pasta inicial), o que confere também o modo passivo/ativo e o firewall. O TLS implícito só é
testado automaticamente contra um servidor de teste local, não contra um servidor FTPS real: confira com o
servidor real antes de usar em produção.

## Tipos de ação
Na API, os campos específicos indicados como `params` são valores de texto e aceitam `${VAR}`.

| Tipo | Para que serve | Principais campos |
|---|---|---|
| Shell | Rodar comandos no host do Deployer | `script`, `workdir`, `shell` (`bash`, `sh`, `pwsh` ou `cmd`), `timeout_secs` |
| SSH | Rodar comandos em um servidor remoto | Integração `ssh`, `script`, `workdir` remoto, `shell` (`bash` ou `sh`), `timeout_secs` |
| SFTP | Enviar arquivos para um servidor remoto | Integração `ssh`. Em `params`, `source`, `target`, `changed_only`, `delete_removed`, `ignore`, `chmod_files`, `chmod_dirs` |
| FTP | Enviar arquivos por FTP ou FTPS | Integração `ftp`. Em `params`, `source`, `target`, `changed_only`, `delete_removed`, `ignore`, `temp_upload` |
| Copiar arquivos | Sincronizar uma pasta local com outra na máquina do Deployer | Em `params`, `source`, `target` (absoluto), `delete_removed`, `ignore` |
| E-mail | Enviar e-mail por SMTP | Integração `smtp`, `script` (corpo). Em `params`, `to`, `cc`, `subject`, `html` (`true` para HTML) |
| Webhook HTTP | Fazer uma requisição HTTP | `url`, `script` (corpo), integração `webhook` opcional. Em `params`, `method` (POST por padrão), `headers`, `content_type` (`application/json` por padrão), `expect_status` (`2xx` por padrão ou lista como `200,201`) |
| Teams | Enviar um Adaptive Card | `script` (mensagem), integração `teams` ou `url` do webhook |
| Telegram | Enviar mensagem pelo bot | `script` (mensagem), integração `telegram` ou `token`, `chat_id` e `url` opcional da API. Em `params`, `parse_mode`, `attach_log` |
| Discord | Enviar mensagem ao canal | `script` (mensagem), integração `discord` ou `url` do webhook |
| Slack | Enviar mensagem ao canal | `script` (mensagem), integração `slack` ou `url` do webhook |
| Aprovação | Pausar a execução até uma decisão | `script` (pergunta), `timeout_secs` opcional |
| Encerrar execução | Terminar o run com sucesso naquele ponto | `script` (mensagem opcional no log, aceita `${VAR}`) |

> **Atenção com `cmd`:** em ações `cmd`, o `cmd.exe` expande `%VAR%` antes de analisar a linha. Um valor que vem de
> fora (`DEPLOYER_COMMIT_MESSAGE`, `DEPLOYER_RUN_COMMENT`, `DEPLOYER_TRIGGERED_BY`, variáveis **Pode ser alterada ao
> executar**) com `&`, `|`, `<`, `>`, `^` ou aspas vira parte da linha e pode executar outro comando. Para usar esses
> valores, prefira `pwsh` (`$env:VAR`) ou `bash` (`"$VAR"`), que tratam o valor como texto. Se precisar de `cmd`,
> use a expansão atrasada (`setlocal EnableDelayedExpansion` e `"!VAR!"`, expandida depois da análise da linha) ou
> ponha a referência entre aspas e valide o valor antes (por exemplo, recuse aspas e `& | < > ^`): só as aspas não
> bastam, porque o próprio valor pode fechá-las.

Processos iniciados em segundo plano por uma ação Shell (`nohup app &`, `./app &`, `start /b`, `Start-Process`)
continuam rodando depois que o passo termina com sucesso, no Linux e no Windows; o cancelamento e o tempo limite
encerram a árvore inteira. Quando o shell termina, o passo espera até 5 segundos pelo fim da saída. Se um processo em
segundo plano herdou a saída e continua com ela aberta, o passo termina com o código de saída do shell e o log ganha
um aviso; o restante da saída desse processo é lido e descartado. Para não perder essa saída, redirecione ao iniciar
(`nohup ./app > app.log 2>&1 &`).

No **Windows**, para ações Shell com `bash` ou `sh`, coloque o Git Bash ou o MSYS2 no `PATH` do processo do Deployer.
A busca no `PATH` ignora os atalhos do WSL em `System32` e `WindowsApps`. Se a busca não encontrar o executável,
o runner passa o nome do shell para a resolução padrão do Windows.

No **SSH**, o script vai pela entrada padrão (`stdin`) de `bash -s` ou `sh -s`. O runner põe `set -e` no início,
exporta as variáveis do run e entra na pasta remota (`workdir`) quando informada. O shell remoto expande as variáveis
usadas no script. O script do usuário roda dentro de `{ ... } </dev/null`: o shell lê o bloco inteiro antes de
executar, então um comando que lê a entrada (`cat`, `read`, `ssh`, `mysql` sem arquivo) recebe entrada vazia em vez
de engolir as linhas seguintes do script; heredocs e `exit N` continuam funcionando. Uma `${VAR}` inexistente ou
vazia no `workdir` faz o passo falhar antes de conectar.

No **SFTP**, `source` parte da pasta de trabalho do pipeline (padrão `.`) e `target` é a pasta remota obrigatória.
A origem precisa ficar **dentro** da pasta de trabalho: caminho absoluto fora dela ou `../` é recusado. No servidor, o envio
recusa destino que seja link simbólico (no arquivo ou numa pasta acima dele, até `target`).
Com `changed_only` ligado (padrão), cada destino guarda o que já recebeu: sobem só os arquivos novos ou alterados
desde o último envio com sucesso e somem do servidor os que saíram da origem. O primeiro envio, um destino novo ou
**Enviar tudo na próxima** (em **Destinos**) fazem envio completo. Cada arquivo sobe com um nome temporário e é
renomeado no fim com `posix-rename`. Em servidor sem essa extensão (o rename do SFTP v3 não substitui um arquivo
existente), o antigo vira uma cópia `.deployer-<aleatório>.tmp`, o novo entra no lugar e a cópia é apagada; se o
novo não entrar, a cópia volta para o lugar (se nem isso der certo, o erro diz onde a cópia ficou). No envio
completo, `delete_removed` (desligado por padrão) remove arquivos ausentes na origem e preserva os ignorados.
`ignore` aceita globs no estilo `.gitignore`, um por linha, e `.git` é sempre ignorado.
`chmod_files` e `chmod_dirs` aceitam permissões octais como `644` e `755`. Links simbólicos locais que apontam para
fora da origem são ignorados. Links remotos nunca são seguidos nem apagados na limpeza.

Regras de caminho do SFTP e do FTP: em `source` e `target`, uma `${VAR}` inexistente ou vazia faz o passo falhar
(vazia, a origem viraria a pasta de trabalho inteira e o destino perderia a subpasta). `target` com `..` é recusado,
e `delete_removed` é recusado com destino vazio, `/`, `.`, `~` ou raiz de unidade (`C:`). Arquivo com `\` ou `..` no
caminho relativo não é enviado nem apagado (num servidor Windows a barra invertida separa pastas e
`..\..\web.config` sairia do destino): o envio falha antes de mandar qualquer arquivo e, na limpeza, o item remoto
com esse nome é mantido.

No **FTP**, `source`, `target`, `changed_only`, `delete_removed` e `ignore` funcionam como no SFTP, inclusive
o registro de cada destino (trocar host, porta ou usuário da integração faz o próximo envio ser completo).
Com `temp_upload` ligado (padrão), cada arquivo sobe como `.deployer-<aleatório>.tmp` na mesma pasta e só então
substitui o antigo; em servidor que não renomeia por cima (como o IIS), o antigo vira uma cópia temporária até o
novo estar no lugar. Desligue se o servidor não permite renomear ou recusa nomes começando com ponto. A
transferência é sempre binária. O FTP não tem `chmod_files` nem `chmod_dirs` e não consegue detectar links
simbólicos no servidor: o envio não recusa destino que seja link, e a limpeza do `delete_removed` mantém os
links que o servidor listar. Servidores sem `MLSD` são listados com `LIST`, que em muitos servidores não mostra
arquivos ocultos (começando com ponto): eles não são apagados pelo `delete_removed`. A limpeza recusa listagens
com mais de 200000 itens ou 64 níveis de pasta, antes de apagar qualquer coisa. Quando o servidor responde `550`
ao apagar um arquivo, ele só conta como "já não existia" depois de o `SIZE` e a listagem da pasta confirmarem;
na dúvida, a ação falha. Se a ação for cancelada ou estourar o tempo limite no meio de um arquivo, pode sobrar
um `.deployer-*.tmp` no servidor (a limpeza do temporário é melhor esforço); o mesmo vale para a cópia do
arquivo antigo quando o servidor não deixa apagá-la depois da troca. Com a integração sem TLS, o log da ação
avisa que a senha e os arquivos trafegam sem criptografia.

Em **Copiar arquivos**, `source` parte da pasta de trabalho do pipeline (padrão `.`) e precisa ficar dentro dela;
`target` é um caminho absoluto que não pode ser a origem, estar dentro dela nem contê-la, não pode ter `..` e não
pode ficar dentro da pasta de dados do Deployer (banco, workspaces) nem contê-la. Uma `${VAR}` inexistente ou vazia
em `workdir`, `source` ou `target` faz o passo falhar. Só copia o que mudou (tamanho ou data de modificação
diferente) e preserva a data. Com `delete_removed`, apaga do destino o que não existe mais na origem, respeitando
`ignore`; é recusado com destino na raiz da unidade ou na pasta pessoal do usuário. `ignore` segue as mesmas regras
do SFTP e do FTP (globs no estilo `.gitignore`: `/build` ou `dist/js` só a partir da raiz da origem, `*.log` em
qualquer pasta; casar uma pasta ignora tudo dentro dela), e `.git` é sempre ignorado.
Links simbólicos são pulados com aviso. O log lista cada arquivo copiado ou apagado e termina com o resumo.

No **Webhook HTTP** com integração, a `url` da ação pode ser um caminho relativo à `base_url` ou uma URL absoluta no
mesmo servidor (esquema, host e porta) da `base_url`; outro servidor é recusado sem enviar nada, porque o
`auth_header` e os cabeçalhos da integração só valem para ela. Uma `${VAR}` inexistente ou vazia na `url` faz o
passo falhar. Com corpo JSON (`content_type` ou cabeçalho `Content-Type` `application/json` ou `...+json`), cada
`${VAR}` do corpo entra com escape de string JSON: use-a entre aspas (`{"msg": "${DEPLOYER_COMMIT_MESSAGE}"}`), e uma
mensagem com aspas não injeta campos. Com outro content-type, o valor vai cru. O log mostra só o método e
`esquema://host[:porta]/caminho` (sem usuário, senha, query ou fragmento); valores de cabeçalho nunca vão para o log.

No **E-mail** com `html` `true`, os valores de `${VAR}` e a mensagem padrão entram com escape HTML (`<` vira
`&lt;`): uma mensagem de commit com `<a href=...>` aparece como texto. O HTML escrito no corpo da ação vai como está.

## Controle das ações
- **Seguir para a próxima ação** (`continue_on_error`): a falha não para o pipeline; o passo fica como
  **Erro ignorado** e roda **Ao ignorar erro** no fim (se a execução terminar com sucesso).
  Pipelines que já usavam essa opção passam a mostrar a execução como **Sucesso com aviso** (âmbar) quando uma
  ação falha com ela, e o log do passo ganha a linha `Erro ignorado: …`.
- Ligue ou desligue a ação sem apagar o cartão. Desligada (`disabled`), ela fica como `skipped`.
- `retries` é o número de tentativas extras após uma falha, inclusive por tempo limite. `retry_interval_secs` é a
  espera em segundos entre elas. O cancelamento interrompe a espera e encerra as tentativas.
- **Arquivos alterados** usa globs do changeset, como `composer.lock` ou `config/Migrations/**`. Sem uma comparação
  com um deploy anterior, a condição passa.
- **Variável igual, diferente ou contém** compara uma variável com o valor informado. O valor aceita `${VAR}`.
- **Disparado por** aceita nomes de usuários ou tipos de disparo (`manual`, `push` ou `webhook`, `schedule`, `retry`).
  Um tipo de disparo só casa com o tipo da execução e qualquer outro item só casa com quem disparou: um usuário cujo
  login é `manual` ou `retry` não satisfaz a condição de tipo. Para citar um usuário com o nome de um tipo, use `@`
  (`@manual`).
- **Dia da semana** roda só nos dias marcados, pelo relógio do servidor. Na API, `value` recebe os dias de `0` (domingo) a `6` (sábado), separados por vírgula, como `1,2,3,4,5`.
- **Faixa de hora** usa o relógio do servidor e o formato `HH:MM`. O início (`key`) é incluído e o fim (`value`) é excluído. Se o início for maior que o fim, a faixa atravessa a meia-noite. Por exemplo, `22:00` a `06:00` vale das 22h às 5h59. Início e fim precisam ser diferentes.
- **Resultado de outra ação** confere uma ação do mesmo run pelo nome (`key`): `success` (terminou com sucesso), `failed` (falhou, inclusive com erro ignorado), `skipped` (foi pulada) ou `suppressed` (falhou com **Seguir para a próxima ação**). Com nomes repetidos vale a primeira outra ação na ordem dos passos. Se a ação ainda não terminou, foi cancelada ou não existe, a condição não vale. Renomear a ação referenciada faz a condição deixar de valer, e a tela avisa.

Por padrão, todas as condições precisam valer (`condition_mode`: `all`). Com **Qualquer uma valer** (`any`), basta uma. Quando a ação não roda, o passo fica como `skipped` e o log mostra o motivo.

## Aprovação manual
A ação **Aprovação** deixa o run em **Aguardando aprovação**. Na tela do run, clique em **Aprovar** para continuar
ou **Rejeitar** para cancelar e rodar **Ao cancelar**. Se `timeout_secs` for atingido, a aprovação é rejeitada automaticamente.
Antes da primeira espera de cada execução, as ações **Aguardando aprovação** (`on_waiting`) rodam com o mesmo ambiente
do run, incluindo `DEPLOYER_RUN_URL`, `DEPLOYER_APPROVAL_QUESTION` (pergunta após expansão de `${VAR}`) e
`DEPLOYER_APPROVAL_STEP` (nome da ação Aprovação). Uma falha de notificação fica registrada como aviso no passo e não
impede a espera nem altera o resultado do run. Se houver várias aprovações, o grupo roda somente antes da primeira.

Pela API, envie `POST /api/runs/{id}/approve` com `{"approve": true, "comment": "Pode publicar"}`.
Use `false` para rejeitar. O comentário é opcional, vai para o log e tem até 500 caracteres numa linha só: quebra de
linha, `\r`, escapes ANSI e outros caracteres de controle respondem `400` no campo `comment`.

## Encerrar execução
A ação **Encerrar execução** (`early_exit`) termina o run com **sucesso** quando roda em **Ao executar**.
As ações seguintes do grupo ficam como `skipped`, com o motivo no log. Depois disso rodam **Em caso de
sucesso**, **Voltou ao normal** e **Ao ignorar erro**, como em qualquer run com sucesso, e
`DEPLOYER_EXIT_STEP` traz o nome da ação que encerrou (vazio nos outros runs). Um run encerrado assim não
conta como último deploy para as **Mudanças** da próxima execução: ela compara com o último run com sucesso
que foi até o fim. Use com condições: por exemplo,
**Variável igual a** `DEPLOYER_STATS_COMMITS` = `0` encerra quando não há commit novo desde o último deploy.
A mensagem (`script`) é opcional e vai para o log. Em qualquer outro grupo, a ação só encerra aquele grupo e
não muda o resultado do run. Tentativas, tempo limite e **Seguir para a próxima ação** não se aplicam (a
interface os esconde; a API ainda valida os limites e ignora os valores na execução).

## Valores entre ações
Acrescente uma linha `NOME=valor` no arquivo indicado por `DEPLOYER_ENV_FILE` para disponibilizar a variável nas
ações seguintes do mesmo run. Em Bash (inclusive em ações SSH):

```bash
printf '%s\n' 'VERSAO=1.2.3' >> "$DEPLOYER_ENV_FILE"
```

Em PowerShell:

```powershell
Add-Content -LiteralPath $env:DEPLOYER_ENV_FILE -Value 'VERSAO=1.2.3' -Encoding UTF8
```

Nomes `DEPLOYER_*` são reservados. A aba **Valores** mostra as variáveis globais, do projeto, do pipeline, do run,
do Deployer e das ações, com a origem de cada uma e os valores secretos mascarados. Os mesmos dados estão em
`GET /api/runs/{id}/values`.

O arquivo pode ser escrito por qualquer ação, inclusive pelo servidor remoto de uma ação SSH, e os valores entram no
ambiente das ações locais seguintes. Por isso, nomes que mudam o comportamento do shell, do carregador ou de
interpretadores são ignorados (com uma linha no log), sem diferenciar maiúsculas, **a menos que a variável esteja
cadastrada** no pipeline, no projeto ou nas globais:

- busca de programas e shell: `PATH`, `PATHEXT`, `COMSPEC`, `PSModulePath`, `SYSTEMROOT`, `WINDIR`, `SHELL`;
- bash/sh: `BASH_ENV`, `ENV`, `SHELLOPTS`, `BASHOPTS`, `PS4`, `PROMPT_COMMAND`, `IFS`, `CDPATH`, `GLOBIGNORE`,
  `BASH_FUNC_*`;
- carregador: `LD_*`, `DYLD_*`;
- configuração e comandos de ferramentas: `HOME`, `USERPROFILE`, `XDG_CONFIG_HOME`, `GIT_*`, `EDITOR`, `VISUAL`,
  `PAGER`, `BROWSER`, `LESSOPEN`, `LESSCLOSE`, `SSH_ASKPASS`, `SSH_ASKPASS_REQUIRE`, `NPM_CONFIG_*`, `YARN_*`;
- interpretadores: `NODE_OPTIONS`, `NODE_PATH`, `PERL5OPT`, `PERL5LIB`, `PERLLIB`, `PERL5DB`, `PYTHONPATH`,
  `PYTHONSTARTUP`, `PYTHONHOME`, `PYTHONUSERBASE`, `PYTHONWARNINGS`, `RUBYOPT`, `RUBYLIB`, `JAVA_TOOL_OPTIONS`,
  `_JAVA_OPTIONS`, `JDK_JAVA_OPTIONS`, `JAVA_OPTS`, `MAVEN_OPTS`, `GRADLE_OPTS`, `CLASSPATH`, `DOTNET_*`,
  `COMPLUS_*`, `CORECLR_*`, `PHPRC`, `PHP_INI_SCAN_DIR`.

Para uma ação passar um desses valores adiante, cadastre a variável (o valor cadastrado pode ficar vazio).

### Variáveis persistentes

Marque **Persistente** em uma variável de texto do pipeline ou do projeto (variáveis globais, de arquivo e de chave
SSH não podem ser persistentes). Se uma ação Shell local ou SSH escrever `NOME=valor` em `$DEPLOYER_ENV_FILE`, o
valor é gravado na variável **no fim do run, só se ele terminar com sucesso**, e vale nas próximas execuções,
inclusive nas que já estiverem na fila. Vale a última atribuição do run, de qualquer ação. Falha ou cancelamento
não gravam nada, e **Rodar de novo** começa do mesmo valor. Um valor dado em **Executar com opções** vale só para
aquele run e não é gravado sozinho; só é gravado se uma ação escrever o valor no arquivo. Vale a variável efetiva:
se o pipeline define `VERSAO` comum e o projeto define `VERSAO` persistente, nada é gravado.

O log da ação que definiu a variável por último mostra o valor antigo e o novo
(`Variavel persistente VERSAO gravada no pipeline: 41 -> 42`). Se a variável for secreta, ou for marcada como
secreta durante o run, o log não mostra os valores. Erro ao gravar aparece no log e não muda o status do run. No
projeto, runs de pipelines diferentes ao mesmo tempo gravam cada um no seu fim: vale a última gravação, com um aviso
no log se o valor mudou durante o run. Para contador, prefira variável do pipeline (os runs de um pipeline são em
fila).

Se uma execução gravar enquanto a tela de configurações está aberta, salvar a tela mantém o valor gravado pela
execução e mostra um aviso. Pela API, cada variável persistente traz `persist_rev` (versão, +1 a cada gravação por
uma execução) e `persisted_at` (data da última gravação), só de leitura. Para trocar o valor de uma variável
persistente, envie o `persist_rev` recebido no `GET`: sem ele, depois da primeira gravação o valor enviado é ignorado
e a resposta `200` traz o valor mantido.

Para um contador, crie `BUILD_NUMERO` com valor inicial `0` e marque **Persistente**. Em Bash:

```bash
PROXIMO=$((BUILD_NUMERO + 1))
echo "BUILD_NUMERO=$PROXIMO" >> "$DEPLOYER_ENV_FILE"
```

Em PowerShell:

```powershell
$proximo = [int]$env:BUILD_NUMERO + 1
Add-Content -LiteralPath $env:DEPLOYER_ENV_FILE -Value "BUILD_NUMERO=$proximo" -Encoding UTF8
```

## Log em seções
Linhas `::group::Título` e `::endgroup::` impressas pelo script viram seções recolhíveis no log, com a duração de cada
uma (ao vivo enquanto roda). Seção com saída de erro ganha um ponto vermelho. No topo do log, **Erros** filtra as linhas
de `stderr` e **Avisos** as linhas com `warn`, `warning`, `aviso` ou `deprecated`. Copiar e baixar mantêm o texto original.

```bash
echo "::group::Dependências"
composer install --no-dev
echo "::endgroup::"
```

### Limites e retenção do log
- Nas ações Shell, cada linha guarda até 64 KiB; o resto da linha é descartado com a marca `… [linha truncada]`.
- Cada passo guarda até **100 mil linhas ou 50 MB** de saída, somando as tentativas. Passado o teto, o log ganha a
  linha `Log cortado: …` e o restante da saída é lido e descartado, sem travar o processo. As mensagens do próprio
  Deployer (tentativas, tempo limite, cancelamento) continuam aparecendo.
- A saída das ações Shell é gravada em lotes (a cada 100 linhas ou 250 ms) e o log ao vivo acompanha cada lote. O
  banco usa WAL com `synchronous=NORMAL`: uma queda do processo não perde nada; uma queda de energia pode perder os
  últimos lotes.
- **Retenção**: as linhas de log dos runs terminados há mais de **90 dias** são apagadas, mas os logs dos **50 runs
  mais recentes de cada pipeline** ficam sempre. O run continua na lista com status, passos, valores e mudanças, e a
  tela mostra **Log removido pela retenção.** A limpeza roda ao iniciar o servidor e uma vez por dia, em lotes
  pequenos para não segurar as execuções. Os valores ficam em `LOG_RETENTION_DAYS` e `LOG_KEEP_RUNS`
  (`src/runs/store.rs`).

## Mudanças da execução (changeset)
Quando a **pasta de trabalho do pipeline** é um repositório git (o caso do deploy por `git fetch` + `git reset --hard`),
o deployer compara o HEAD dessa pasta com o HEAD do **último run com sucesso** do mesmo pipeline (runs terminados pela ação **Encerrar execução** não contam), como o
"Git changeset base: Last commit" do Buddy. Sem deploy anterior, compara com o commit anterior ao HEAD.
Pasta sem git: nada muda, o run só não tem a aba preenchida.

- O cálculo é refeito **antes de cada passo** quando o HEAD muda. Então a ação que faz o `git reset` já deixa as
  mudanças prontas para as ações seguintes e para os grupos de falha/sucesso.
- O git roda só em modo leitura (`rev-parse`, `log`, `diff-tree`), com caminhos literais (`GIT_LITERAL_PATHSPECS`:
  um arquivo chamado `:(top)` não vira padrão do git). Ficam guardados até 100 commits e 500 arquivos por run; os
  totais contam tudo.
- Runs manuais e "executar novamente" mostram como commit o HEAD que foi de fato publicado. Os de push mantêm o
  commit do webhook.
- Aba **Mudanças** no run: commits, arquivos agrupados por pasta (adicionado, alterado, removido, renomeado, binário),
  linhas +/− e o diff de cada arquivo ao clicar (até 512 KB).
- A mensagem padrão do Teams/Telegram ganha `Mudancas: 4 commits, 5 arquivos (+2 ~3 -0)` e os 5 commits mais novos.

| Variável | Conteúdo |
|---|---|
| `DEPLOYER_PRE_COMMIT` | sha do último deploy com sucesso (vazio no primeiro). Já existe no primeiro passo |
| `DEPLOYER_HEAD_COMMIT` | sha do HEAD da pasta no momento do passo |
| `DEPLOYER_CHANGELOG` | um commit por linha: `abc1234 assunto (autor)` |
| `DEPLOYER_CHANGED_FILES` | um arquivo por linha com a letra do git: `M src/x.php`, `A config/Migrations/y.php` |
| `DEPLOYER_FILES_ADDED`, `DEPLOYER_FILES_CHANGED`, `DEPLOYER_FILES_DELETED` | caminhos, um por linha |
| `DEPLOYER_STATS_COMMITS`, `DEPLOYER_STATS_FILES`, `DEPLOYER_STATS_ADDED`, `DEPLOYER_STATS_CHANGED`, `DEPLOYER_STATS_DELETED` | contagens |
| `DEPLOYER_CHANGES_SUMMARY` | o resumo usado na mensagem padrão |

As listas são cortadas em ~4 KB cada (o Windows limita o tamanho do ambiente) e terminam com `... e mais N`.
Exemplo, rodar o composer só quando ele mudou:

```bash
if echo "$DEPLOYER_CHANGED_FILES" | grep -q ' composer.lock$'; then composer install --no-dev; fi
```

## Linux como serviço (systemd)

### Instalação pelo script

Num servidor Linux x86_64 com systemd, o `install.sh` baixa a última release estável do GitHub e instala o deployer
como serviço:

```bash
curl -fsSL https://raw.githubusercontent.com/deverity/deployer/master/install.sh | sudo sh
```

No fim, ele mostra o endereço e o código de instalação do [primeiro acesso](#primeira-execução-assistente). O script:

1. consulta a release, baixa o `deployer-linux-x64` e o `SHA256SUMS` e confere o hash e a versão que o binário informa;
2. cria a conta `deployer`, se ela não existir, com home em `/home/deployer`. As ações dos pipelines rodam com essa
   conta, então as chaves SSH e as credenciais Git ficam nela;
3. instala o executável em `/opt/deployer`, pasta da conta, para o [atualizador do app](#atualização-pelo-app) poder
   trocá-lo;
4. cria a pasta de dados `/var/lib/deployer` (`700`), o arquivo de variáveis `/etc/deployer/deployer.env` (`600`, do
   root) e a unit `/etc/systemd/system/deployer.service`;
5. ativa e inicia o serviço e confere se ele ficou de pé.

As opções vão depois de `sh -s --`:

```bash
curl -fsSL https://raw.githubusercontent.com/deverity/deployer/master/install.sh | sudo sh -s -- --version 0.2.0 --addr 127.0.0.1:8099
```

| Opção | Padrão | Para quê |
|---|---|---|
| `--version X.Y.Z` | última release estável | versão a instalar, inclusive pre-release ou mais antiga |
| `--user NOME` | `deployer` | conta que roda o serviço; é criada se não existir |
| `--dir PASTA` | `/opt/deployer` | pasta só do executável, que precisa ser da conta (não use `/usr/local/bin`) |
| `--data PASTA` | `/var/lib/deployer` | pasta de dados |
| `--addr IP:PORTA` | `0.0.0.0:8099` | endereço de escuta, gravado no `deployer.env` como `DEPLOYER_ADDR` |
| `--repo DONO/NOME` | `deverity/deployer` | repositório das releases (ex.: um fork) |

**Repositório privado**: use um token *fine-grained* só com leitura de *Contents* do repositório, para baixar o script
e a release. O script guarda o token no `deployer.env` (`DEPLOYER_UPDATE_TOKEN`), e o atualizador do app passa a usá-lo:

```bash
read -rs TOKEN   # cole o token; assim ele não fica no histórico do shell
curl -fsSL -H "Authorization: token $TOKEN" https://raw.githubusercontent.com/deverity/deployer/master/install.sh | sudo GITHUB_TOKEN="$TOKEN" sh
```

**Rodar de novo** troca o executável pela versão pedida e mantém os dados, o `config.json` e o `deployer.env`. A conta
e as pastas que não forem informadas vêm da unit instalada, inclusive de uma feita à mão como a do exemplo abaixo. Se a
versão nova não ficar de pé, o script põe a anterior de volta. Quando a versão instalada é mais nova que a última
estável (ex.: uma pre-release), ele só troca o executável com `--version`. Depois da instalação, o caminho normal para
atualizar é a aba [Atualizações](#atualização-pelo-app).

Ajustes:

- Variáveis do serviço (`DEPLOYER_PUBLIC_URL`, `DEPLOYER_ADDR` etc.) ficam em `/etc/deployer/deployer.env`. Depois de
  mudar, rode `sudo systemctl restart deployer`. Elas valem mais que o `config.json` e que os campos da interface.
- Outras mudanças na unit: `sudo systemctl edit deployer`. O script reescreve a `deployer.service` ao rodar de novo
  (guarda a anterior em `deployer.service.bak`), mas não mexe nesses ajustes.
- Firewall: libere a porta (ex.: `sudo ufw allow 8099/tcp`), ou deixe o deployer só local, com
  `--addr 127.0.0.1:8099`, atrás de um [proxy reverso](#atrás-de-proxy-reverso-https).

Para remover:

```bash
sudo systemctl disable --now deployer
sudo rm /etc/systemd/system/deployer.service && sudo systemctl daemon-reload
sudo rm -r /opt/deployer /etc/deployer   # /var/lib/deployer tem o banco: apague só se não precisar mais
```

### Unit manual

Use uma conta dedicada, como `deployer` neste exemplo, com acesso de escrita à pasta de dados e acesso às chaves SSH e credenciais Git usadas nas ações. Os segredos podem ser salvos pelo assistente no `config.json` da pasta indicada por `--data`.

```ini
# /etc/systemd/system/deployer.service
[Unit]
Description=deployer
After=network-online.target
Wants=network-online.target

[Service]
User=deployer
WorkingDirectory=/opt/deployer
ExecStart=/opt/deployer/deployer --data /var/lib/deployer
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

Ao iniciar, o deployer deixa a pasta de dados com `700` e o banco com `600` (dono: o usuário do `User=`). Se a pasta já
existia com outro dono, ajuste antes: `sudo chown -R deployer: /var/lib/deployer`. A unit não muda o `UMask` padrão de
propósito: com `UMask=0077`, os arquivos que as ações criam (Copiar, `git pull`, build) ficariam legíveis só pela conta
`deployer`, e um servidor web que roda com outro usuário (ex.: `www-data`) deixaria de ler o site publicado.

## Windows como serviço (tarefa agendada)

O assistente gera `instalar-servico.ps1`, que registra a tarefa `Deployer` para iniciar com a máquina. Rode o script num PowerShell como administrador.

- O script pede a senha da conta que vai rodar o Deployer, e o Agendador de Tarefas guarda essa senha. Assim a tarefa consegue usar as credenciais Git salvas no Gerenciador de Credenciais do Windows (git por HTTPS) e acessar pastas de rede. Se a senha da conta mudar, rode o script de novo.
- A tarefa roda **sem elevação** (`-RunLevel Limited`): as ações têm as permissões normais da conta. Troque por `Highest` no script só se alguma ação exigir administrador.
- A pasta de dados fica só para a conta que roda o deployer, `SYSTEM` e Administradores. Rode o assistente e a tarefa com a mesma conta (o script já sugere a conta atual). Se a tarefa passar a usar outra conta, dê acesso a ela antes de iniciar, num PowerShell como administrador (a segunda linha cobre o `config.json`, que tem permissão própria):

  ```powershell
  icacls 'C:\caminho\data' /grant 'DOMINIO\conta:(OI)(CI)F'
  icacls 'C:\caminho\data\*' /grant 'DOMINIO\conta:F'
  ```

## Atualização pelo app

Em **Máquina → Atualizações**, o admin vê a versão em uso e as releases publicadas no GitHub, com as notas, e instala a
que quiser. O deployer consulta o GitHub a cada 12 horas e marca o link Máquina quando há versão nova. Nada é instalado
sem um admin pedir.

Ao instalar, o deployer:

1. baixa o binário da plataforma, o `SHA256SUMS` e a assinatura `SHA256SUMS.minisig`;
2. confere a assinatura com a chave pública embutida no executável, o hash do binário e se o binário roda nesta máquina
   dizendo ser a versão pedida;
3. confere que não há execução em andamento (com execução rodando, a instalação fica bloqueada) e recusa execuções novas
   até reiniciar;
4. copia o banco e o `config.json` para `<dados>/updates/backups/`;
5. guarda o executável atual ao lado dele como `<nome>.prev` (ex.: `deployer.prev.exe`), põe o novo no lugar e reinicia.
   Fica fora do ar alguns segundos.

**Voltar para a anterior**: o botão *Voltar para vX* troca pelo executável anterior guardado, sem baixar nada. O banco fica
como está: as migrações só acrescentam tabelas e colunas, e a versão anterior ignora o que não conhece. Marque *Restaurar
também o banco* para voltar à cópia feita na troca. Isso perde execuções, logs e alterações feitas depois, e pode pedir
login de novo. Também dá para instalar qualquer versão da lista, inclusive mais antiga, desde que ela já tenha o atualizador.

**Volta automática**: a versão nova fica em teste por 30 segundos depois de subir. Se cair nesse tempo, ou nem iniciar, o
deployer põe a anterior de volta, restaura o banco da cópia e registra o motivo no histórico da aba.

**Reinício**: o processo que o serviço inicia é um supervisor pequeno, que roda o servidor como processo filho (o mesmo
executável). Para trocar de versão, o servidor sai e o supervisor sobe o executável novo. A tarefa agendada do Windows, a
unit do systemd e a execução no console continuam iguais, e parar o serviço encerra os dois processos. O próprio
supervisor só muda de versão quando o serviço ou a máquina reiniciam. Com `DEPLOYER_NO_SUPERVISOR=1` o servidor roda sem
supervisor e não se atualiza pelo app.

Requisitos:

- A conta que roda o deployer precisa gravar na pasta do executável, porque o binário novo e o anterior ficam ao lado
  dele. Sem essa permissão (ex.: em `C:\Program Files` ou `/usr/local/bin`), a aba mostra o bloqueio.
- Acesso a `api.github.com` e ao download dos arquivos (`objects.githubusercontent.com`), com o proxy do sistema.
- Repositório privado: informe na aba, ou em `DEPLOYER_UPDATE_TOKEN`, um token *fine-grained* só com leitura de
  *Contents* do repositório. Outro repositório (ex.: um fork): campo Repositório ou `DEPLOYER_UPDATE_REPO`. As variáveis
  de ambiente têm precedência sobre a aba. No GitHub Enterprise, aponte `DEPLOYER_UPDATE_API` para
  `https://<servidor>/api/v3`.
- A primeira versão com o atualizador é instalada à mão: troque o executável e reinicie o serviço. No Linux, o
  [install.sh](#instalação-pelo-script) faz isso, inclusive numa instalação feita com a unit manual. Daí em diante, pela
  aba.

Ficam guardadas as 5 cópias do banco mais recentes, além das que a volta ainda usa. Com logs grandes, elas ocupam espaço
na pasta de dados.

## Publicar uma versão

Para quem mantém o deployer. Uma vez só:

1. Instale o minisign: `scoop install minisign`, ou baixe em https://github.com/jedisct1/minisign/releases e ponha no PATH.
2. Gere o par de chaves, com uma senha:
   ```bat
   mkdir "%USERPROFILE%\.minisign"
   minisign -G -f -p minisign.pub -s "%USERPROFILE%\.minisign\deployer.key"
   ```
3. Faça commit do `minisign.pub`: é a chave pública, embutida em todo build. Guarde a chave privada e a senha fora do
   repositório, com backup. Sem elas, os deployers instalados não aceitam mais nenhuma release, e seria preciso trocar o
   executável à mão em cada máquina. Para usar a chave em outro lugar, defina `MINISIGN_KEY`.

A cada versão:

1. Suba `version` no `Cargo.toml` (ex.: `0.2.0`) e faça commit.
2. Rode `build-release.bat`. Ele limpa `target\dist`, gera os binários e o `SHA256SUMS`, pede a senha da chave, assina
   (`SHA256SUMS.minisig`, com o comentário `deployer v0.2.0`) e confere a assinatura com o `minisign.pub` do repositório.
3. No GitHub, crie a release com a tag `v0.2.0` e anexe todos os arquivos de `target\dist`. As notas da release aparecem
   na aba Atualizações. Marque *pre-release* nas versões de teste: elas aparecem na lista, mas não contam como versão nova
   (nem para o `install.sh` sem `--version`).

O [install.sh](#instalação-pelo-script) precisa do `deployer-linux-x64` na release: gere-a com o `cargo-zigbuild` e o
`zig` no PATH. O comando de instalação baixa o script do branch `master`, então ele só vale depois de chegar lá (com o
git flow, ao fechar a release).

A assinatura vale só para a versão assinada: uma release antiga republicada com tag nova é recusada.

## Desenvolvimento
`cargo test` roda os testes de banco, runner e API.

A interface é **Vue 3 + TypeScript** (Vite, Pinia, vue-router) em `ui/`. O `cargo build` compila a interface sozinho
(`build.rs` roda `npm ci`/`npm run build` em `ui/` quando algo ali muda) e embute o `ui/dist` no binário: o servidor continua
sendo um arquivo só. Para compilar é preciso **Node.js 20.19+** na máquina; sem Node, copie um `ui/dist` pronto e compile com
`DEPLOYER_SKIP_UI_BUILD=1`.

Para mexer na interface com recarga instantânea, deixe um deployer rodando e, em outro terminal:
```bash
cd ui
npm run dev          # http://localhost:5173, API repassada para http://127.0.0.1:8099
DEPLOYER_URL=http://127.0.0.1:8097 npm run dev   # outro deployer
npm run typecheck    # checagem de tipos (vue-tsc)
```

O código é organizado por domínio. Cada pasta traz o modelo, o acesso ao banco (`store.rs`), as rotas (`api.rs`) e os testes daquele assunto:

```
src/
  main.rs            configuração (variáveis DEPLOYER_*) e inicialização
  infra/             compartilhado: Id e now(), banco (conexão, schema, migrações), eventos SSE, HTTP (router, erros)
  users/             usuários, papéis, senhas (password.rs), sessão e middleware (session.rs)
  projects/          projetos e membros
  pipelines/         pipelines, ações, variáveis e o webhook de push (webhook.rs)
  runs/              execuções, logs, mudanças (changeset.rs) e o executor:
    runner/          fila e grupos (mod.rs), processos (shell.rs), Teams/Telegram (notify.rs)
  update/            atualização pelo app: releases do GitHub, assinatura, troca de binário e o supervisor
build.rs             compila a interface e embute ui/dist
ui/src/
  api/               cliente HTTP (client.ts) e tipos da API (types.ts, espelham os modelos Rust)
  stores/            sessão (session.ts) e dados compartilhados com a barra lateral (catalog.ts)
  lib/               formatos, cores ANSI, tempo real (SSE), avisos, confirmação, preferências, ícones
  components/ui/     peças reaproveitáveis (ícone, status, modal, avatar, estados de página...)
  components/<dominio>/  modais e pedaços de cada assunto (projects, users, pipelines, runs)
  views/             uma tela por rota (Home, Project, Users, Pipeline, Run, Auth)
  layout/            moldura do app e barra lateral
  styles/style.css   sistema visual (tema claro/escuro)
```

Para um recurso novo, comece pelo domínio dele: o tipo em `<dominio>/mod.rs`, as consultas em `store.rs` (com teste),
a rota em `api.rs` (registrada em `routes()`), o tipo em `ui/src/api/types.ts` e a tela em `ui/src/views/`.
