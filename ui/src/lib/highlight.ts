// Realce de codigo (cores do Monokai, classes tk-* do style.css) para scripts, JSON e arquivos de configuracao.
// So pinta: o texto que sai e sempre o que entrou, mesmo com o script pela metade ou invalido.
import { esc } from './ansi';

export type CodeLang = 'bash' | 'powershell' | 'cmd' | 'json' | 'ini' | 'text';

/** c comentario, s texto, k palavra-chave, f comando, b embutido/tipo/chave, v variavel, n numero/opcao, o operador */
type Kind = '' | 'c' | 's' | 'k' | 'f' | 'b' | 'v' | 'n' | 'o';

/** Acima disso (ex.: variavel do tipo arquivo com 256 KB) o texto aparece sem cor, para nao pesar a digitacao. */
const MAX_LENGTH = 60_000;
/** Limite de $( ${ ( aninhados seguidos pela recursao. */
const MAX_DEPTH = 50;

class Scanner {
  i = 0;
  private out: [Kind, string][] = [];
  constructor(readonly src: string) {}

  get done() { return this.i >= this.src.length; }
  /** O proximo caractere e `ch`? */
  is(ch: string) { return this.src[this.i] === ch; }

  /** Trecho que casa com `re` (sticky) na posicao atual, sem avancar. */
  peek(re: RegExp): RegExpExecArray | null {
    re.lastIndex = this.i;
    return re.exec(this.src);
  }
  /** Emite os proximos `length` caracteres. Unico jeito de avancar: nada se perde nem se repete. */
  emit(kind: Kind, length: number) {
    if (length <= 0) return;
    const text = this.src.slice(this.i, this.i + length);
    const last = this.out[this.out.length - 1];
    if (last && last[0] === kind) last[1] += text;
    else this.out.push([kind, text]);
    this.i += length;
  }
  /** Emite o que casar com `re`; devolve o texto, ou '' se nao casou. */
  take(kind: Kind, re: RegExp): string {
    const text = this.peek(re)?.[0] ?? '';
    this.emit(kind, text.length);
    return text;
  }
  html(): string {
    this.emit('', this.src.length - this.i);
    return this.out.map(([kind, text]) => (kind ? `<span class="tk-${kind}">${esc(text)}</span>` : esc(text))).join('');
  }
}

const words = (list: string) => new Set(list.split(' '));

// ---------- bash / sh ----------

const SH_KEYWORDS = words('if then else elif fi for while until do done case esac in function select time ! { }');
/** depois destas ainda vem um comando */
const SH_BEFORE_COMMAND = words('if then else elif while until do time ! {');
const SH_BUILTINS = words('[ [[ . : alias bg break builtin cd command continue declare dirs disown echo env eval exec exit export false fg getopts hash jobs kill let local mapfile nohup popd printf pushd pwd read readarray readonly return set shift shopt source sudo test time trap true type typeset ulimit umask unalias unset wait xargs');
/** recebem outro comando como argumento */
const SH_WRAPPERS = words('builtin command env eval exec nohup sudo xargs');
const SH_DECLARE = words('declare export local readonly typeset');
const SUDO_OPTION_WITH_VALUE = /^-[CDghpRTUu]$/;

function bash(s: Scanner) {
  const heredocs: { tag: string; tabs: boolean; raw: boolean }[] = [];
  let depth = 0;

  function nested(close: string, commands = true) {
    if (depth >= MAX_DEPTH) return;
    depth++;
    code(close, commands);
    depth--;
    if (s.is(close)) s.emit('o', 1);
  }

  function dollar(kind: Kind) {
    if (depth >= MAX_DEPTH) return s.emit(kind, 1);
    depth++;
    expansion(kind);
    depth--;
  }

  function expansion(kind: Kind) {
    if (s.take('o', /\$\(\(/y)) arithmetic();
    else if (s.take('o', /\$\(/y)) nested(')');
    else if (s.take('v', /\$\{[#!]?[\w@*#?!$-]*/y)) {
      while (!s.done && !s.is('}')) {
        if (s.take('v', /[^}'"$\\\n]+/y)) continue;
        if (s.is('\n')) return; // chave ainda nao fechada: nao pinta o resto do script
        if (s.is('"')) doubleQuoted();
        else if (s.is('$')) dollar('v');
        else if (!s.take('n', /\\[^]/y) && !s.take('s', /'[^']*'/y)) s.emit('v', 1);
      }
      s.take('v', /\}/y);
    } else if (!s.take('v', /\$(?:[A-Za-z_]\w*|[0-9@*#?$!-])/y)) s.emit(kind, 1);
  }

  function arithmetic() {
    while (!s.done) {
      if (s.take('o', /\)\)/y)) return;
      if (s.is('$')) dollar('');
      else if (!s.take('n', /\d+/y) && !s.take('o', /[-+*/%<>=!&|^~?:]+/y) && !s.take('', /[\w\s]+/y)) s.emit('', 1);
    }
  }

  function doubleQuoted() {
    s.emit('s', 1);
    while (!s.done) {
      if (s.take('s', /[^"\\$`]+/y)) continue;
      if (s.is('"')) return s.emit('s', 1);
      if (s.is('$')) dollar('s');
      else if (s.is('`')) backtick();
      else if (!s.take('n', /\\[$`"\\\n]/y)) s.emit('s', 1);
    }
  }

  function backtick() {
    s.emit('o', 1);
    nested('`');
  }

  /** Resto da palavra atual: aspas, variaveis e texto literal pintado com `kind`. */
  function word(kind: Kind, close: string) {
    while (!s.done && !s.peek(/[\s;|&()<>]/y)) {
      if (s.is('`') && close === '`') return;
      if (s.take(kind, /[^\s;|&()<>'"`\\$]+/y)) continue;
      if (s.is('"')) doubleQuoted();
      else if (s.is('`')) backtick();
      else if (s.take('s', /\$'(?:[^'\\]|\\[^])*'?|'[^']*'?/y)) continue;
      else if (s.is('$')) dollar(kind);
      else if (s.peek(/\\\n/y)) return;
      else if (!s.take('n', /\\[^]/y)) s.emit(kind, 1);
    }
  }

  function heredocBodies() {
    for (const { tag, tabs, raw } of heredocs.splice(0)) {
      while (!s.done) {
        const line = s.peek(/[^\n]*/y)![0];
        if ((tabs ? line.replace(/^\t+/, '') : line) === tag) {
          s.emit('k', line.length);
          break;
        }
        while (!s.done && !s.is('\n')) {
          if (raw) s.take('s', /[^\n]+/y);
          else if (s.take('s', /[^\n\\$`]+/y)) continue;
          else if (s.is('$')) dollar('s');
          else if (s.is('`')) backtick();
          else if (!s.take('n', /\\[$`\\]/y)) s.emit('s', 1);
        }
        s.take('s', /\n/y);
      }
      s.take('', /\n/y);
    }
  }

  /** Comandos ate `close` (sem consumir) ou o fim. `commands` falso: lista de valores, como em NOMES=(a b). */
  function code(close: string, commands: boolean) {
    let command = commands; // a proxima palavra e um comando
    let wrapper = '';
    let declare = false;
    let loop = ''; // for/case/select esperando o "in"
    let skip = false; // a proxima palavra e valor de uma opcao do sudo
    let functionName = false;
    let cases = 0;
    let pattern = false; // padrao do case, ate o ")"
    const restart = () => { command = commands; wrapper = ''; declare = false; skip = false; };

    while (!s.done) {
      if (s.is(close) && !pattern) return;
      if (s.is('\n')) {
        s.emit('', 1);
        if (heredocs.length) heredocBodies();
        restart();
        continue;
      }
      if (s.take('', /(?:[^\S\n]|\\\n)+/y) || s.take('c', /#[^\n]*/y)) continue;

      const heredoc = s.take('o', /\d*<<-?(?!<)/y);
      if (heredoc) {
        s.take('', /[ \t]+/y);
        const tag = s.peek(/'([^'\n]*)'|"([^"\n]*)"|(\\?)([^\s;|&()<>'"`$\\]+)/y);
        if (tag) {
          heredocs.push({ tag: tag[1] ?? tag[2] ?? tag[4], tabs: heredoc.endsWith('-'), raw: tag[4] === undefined || tag[3] !== '' });
          s.emit('k', tag[0].length);
        }
        continue;
      }
      // redirecionamento: o destino nao e comando nem muda o que vem depois
      if (s.take('o', /&>>?|\d*(?:<<<|<>|>>|>\||[<>]&(?:\d+-?|-)?|[<>](?!\())/y)) {
        s.take('', /[ \t]+/y);
        word('', close);
        continue;
      }
      if (command && s.take('o', /\(\(/y)) { arithmetic(); command = false; continue; }
      if (loop === 'for' && s.take('o', /\(\(/y)) { arithmetic(); loop = ''; continue; }
      if (s.take('o', /[<>]?\(/y)) {
        if (!pattern) { nested(')', commands); command = commands; }
        continue;
      }
      const operator = s.take('o', /;;&|;;|;&|&&|\|\||\|&|[;|&)]/y);
      if (operator) {
        restart();
        if (operator === ')') pattern = false;
        else if (cases && /^;[;&]/.test(operator)) pattern = true;
        continue;
      }

      // palavra
      const literal = s.peek(/[^\s;|&()<>'"`\\$]+(?=[\s;|&()<>]|$)/y)?.[0] ?? '';
      if (pattern && literal !== 'esac') { word('s', close); continue; }
      if (loop && literal === 'in') {
        s.emit('k', 2);
        if (loop === 'case') { cases++; pattern = true; }
        loop = '';
        continue;
      }
      if (loop) { word(loop === 'case' ? '' : 'v', close); continue; }
      if (functionName) { functionName = false; word('f', close); command = commands; continue; }
      if (skip) { skip = false; word('', close); continue; }

      if ((command || declare) && s.take('v', /[A-Za-z_]\w*(?:\[[^\]\s]*\])?(?=\+?=)/y)) {
        s.take('o', /\+?=/y);
        if (s.take('o', /\(/y)) nested(')', false);
        else word('', close);
        continue;
      }
      if (command && !(wrapper && literal.startsWith('-'))) {
        if (SH_KEYWORDS.has(literal) && !wrapper) {
          s.emit('k', literal.length);
          command = SH_BEFORE_COMMAND.has(literal);
          if (literal === 'for' || literal === 'case' || literal === 'select') loop = literal;
          else if (literal === 'function') functionName = true;
          else if (literal === 'esac') { cases = Math.max(0, cases - 1); pattern = false; }
          continue;
        }
        const builtin = SH_BUILTINS.has(literal);
        wrapper = SH_WRAPPERS.has(literal) ? literal : '';
        declare = SH_DECLARE.has(literal);
        command = wrapper !== '';
        word(builtin ? 'b' : 'f', close);
        continue;
      }
      if (wrapper === 'sudo' && SUDO_OPTION_WITH_VALUE.test(literal)) skip = true;
      if (s.take('n', /--?[A-Za-z0-9?][\w.-]*/y)) {
        s.take('o', /=/y);
        word('', close);
      } else if (literal === ']' || literal === ']]') s.emit('b', literal.length);
      else if (/^(?:[=!]=|=~?|!)$/.test(literal)) s.emit('o', literal.length);
      else word(/^\d+(?:\.\d+)?$/.test(literal) ? 'n' : '', close);
    }
  }

  code('', true);
}

// ---------- PowerShell ----------

const PS_KEYWORDS = words('begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach function if in param process return switch throw trap try until using while');
const PS_VARIABLE = /\$(?:\{[^}\n]{0,200}\}|(?:[A-Za-z]+:)?[A-Za-z_]\w*|[$?^_0-9])/y;

function powershell(s: Scanner) {
  function doubleQuoted(end: RegExp) {
    while (!s.done) {
      if (s.take('s', end)) return;
      if (s.take('s', /[^"`$\n]+/y) || s.take('n', /`[^]/y) || s.take('v', PS_VARIABLE) || s.take('s', /""/y)) continue;
      if (s.take('o', /\$\(/y)) subexpression();
      else s.emit('s', 1);
    }
  }
  let depth = 0;
  function subexpression() {
    if (depth >= MAX_DEPTH) return;
    depth++;
    code(true);
    depth--;
    s.take('o', /\)/y);
  }

  function code(inside: boolean) {
    let command = true;
    let value = false; // depois de um valor, -eq e -f sao operadores; depois de um comando, opcoes
    let parens = 0;
    const operand = () => { command = false; value = true; };
    while (!s.done) {
      if (inside && !parens && s.is(')')) return;
      if (s.take('', /\n/y)) { command = true; value = false; continue; }
      if (s.take('', /(?:[^\S\n]|`\n)+/y)) continue;
      if (s.take('c', /<#[^]*?(?:#>|$)/y) || s.take('c', /#[^\n]*/y)) continue;
      if (s.take('s', /@'[^\S\n]*\n[^]*?(?:\n'@|$)/y)) { operand(); continue; }
      if (s.take('s', /@"[^\S\n]*\n/y)) { doubleQuoted(/(?<=\n)"@/y); operand(); continue; }
      if (s.take('s', /'(?:[^']|'')*'?/y)) { operand(); continue; }
      if (s.take('s', /"/y)) { doubleQuoted(/"(?!")/y); operand(); continue; }
      if (s.take('v', PS_VARIABLE) || s.take('v', /@[A-Za-z_]\w*/y)) { operand(); continue; }
      if (s.take('b', /\[[A-Za-z_][\w.]*(?:\[\])?\]/y)) { operand(); continue; }
      const open = s.take('o', /[$@]?\(|@?\{/y);
      if (open) { if (open.endsWith('(')) parens++; command = true; value = false; continue; }
      if (s.is(')')) { if (parens) parens--; s.emit('o', 1); operand(); continue; }
      if (s.take('o', /&&|\|\||[;|&]|[-+*/%]?=/y)) { command = true; value = false; continue; }
      if (value && s.take('', /\.[A-Za-z_]\w*/y)) continue;
      if (s.take('o', /-not(?![\w-])/iy)) { command = true; continue; }
      if (value && s.take('o', /-(?:and|or|xor|band|bor|bnot|shl|shr|join|split|f|is|isnot|as|[ci]?(?:eq|ne|gt|ge|lt|le|like|notlike|match|notmatch|contains|notcontains|in|notin|replace))(?![\w-])/iy)) continue;
      if (s.take('n', /--?[A-Za-z][\w-]*/y)) { s.take('', /:/y); continue; }
      if (s.take('n', /\d+(?:\.\d+)?(?:[kmgt]b)?(?![\w.-])/iy)) { operand(); continue; }
      const word = s.peek(/[^\s'"`$(){}\[\];|&,=<>]+/y)?.[0];
      if (!word) { s.take('o', /[}<>]+/y) || s.emit('', 1); continue; }
      if (command && s.peek(/[\w-]+[^\S\n]*=(?!=)/y)) s.emit('', word.length); // chave de @{ Nome = valor }
      else if (PS_KEYWORDS.has(word.toLowerCase()) && (command || word.toLowerCase() === 'in')) {
        s.emit('k', word.length);
        command = /^(?:else|try|finally|do|return|process|begin|end|exit|throw)$/i.test(word);
        continue;
      } else if (/^[A-Za-z]+-[A-Za-z]\w*$/.test(word) && command) s.emit('b', word.length);
      else s.emit(command ? 'f' : '', word.length);
      command = false;
      value = false;
    }
  }

  code(false);
}

// ---------- cmd ----------

const CMD_KEYWORDS = words('call defined do else equ errorlevel exist exit for geq goto gtr if in leq lss neq not');
const CMD_BEFORE_COMMAND = words('call do else');
const CMD_BUILTINS = words('cd chdir cls copy del dir echo endlocal erase md mkdir mklink move path pause popd pushd rd ren rename rmdir set setlocal shift start title type ver verify');
const CMD_VARIABLE = /%%?~[A-Za-z$:]*[0-9A-Za-z]|%%[A-Za-z]|%[0-9*]|%[^%\s"]+%|![A-Za-z_][^!\s"]*!/y;

function cmd(s: Scanner) {
  let command = true;
  let condition = false; // dentro do "if": o comando vem depois da comparacao
  let list = false; // "in" do for: o parentese abre uma lista, nao comandos
  while (!s.done) {
    if (s.take('', /\n/y)) { command = true; condition = false; continue; }
    if (s.take('', /[^\S\n]+/y)) continue;
    if (command) {
      if (s.take('o', /@/y)) continue;
      if (s.take('c', /(?:::|rem(?![^\s]))[^\n]*/iy)) continue;
      if (s.take('f', /:[^\s:]+/y)) { command = false; continue; }
    }
    if (s.take('v', CMD_VARIABLE)) continue;
    if (s.take('s', /"/y)) {
      while (!s.done && !s.is('\n') && !s.take('s', /"/y)) {
        if (!s.take('s', /[^"%!\n]+/y) && !s.take('v', CMD_VARIABLE)) s.emit('s', 1);
      }
      command = false;
      continue;
    }
    if (s.take('n', /\^[^]/y)) continue;
    if (s.take('o', /&&|\|\||[&|()]/y)) { command = !list; condition = list = false; continue; }
    if (s.take('o', /\d?>>?(?:&\d)?|<|==/y)) continue;
    if (!command && s.take('n', /(?:\/|--?)[A-Za-z?][\w:-]*/y)) continue;
    const word = s.peek(/[^\s"%!^&|()<>=]+/y)?.[0];
    if (!word) { s.emit('', 1); continue; }
    const lower = word.toLowerCase();
    if (CMD_KEYWORDS.has(lower) && (command || condition || lower === 'do' || lower === 'in')) {
      s.emit('k', word.length);
      condition = lower === 'if' || (condition && !command);
      command = CMD_BEFORE_COMMAND.has(lower);
      list = lower === 'in';
    } else if (command) {
      s.emit(CMD_BUILTINS.has(lower) ? 'b' : 'f', word.length);
      command = false;
    } else s.emit(/^\d+$/.test(word) ? 'n' : '', word.length);
  }
}

// ---------- JSON, INI/.env e texto com ${VAR} ----------

// tamanho limitado: muitos ${ sem fechar nao podem reler o texto inteiro a cada um
const TEMPLATE_VARIABLE = /\$\{[^}\n]{0,200}\}/y;

function json(s: Scanner) {
  while (!s.done) {
    if (s.take('', /[\s,]+/y) || s.take('v', TEMPLATE_VARIABLE)) continue;
    if (s.is('"')) {
      const kind: Kind = s.peek(/"(?:[^"\\\n]|\\.)*"\s*:/y) ? 'b' : 's';
      s.emit(kind, 1);
      while (!s.done && !s.is('\n') && !s.take(kind, /"/y)) {
        if (!s.take(kind, /[^"\\$\n]+/y) && !s.take('n', /\\./y) && !s.take('v', TEMPLATE_VARIABLE)) s.emit(kind, 1);
      }
    } else if (!s.take('n', /-?\d[\d.eE+-]*|\b(?:true|false|null)\b/y) && !s.take('', /[\w:[\]{}]+/y)) s.emit('', 1);
  }
}

function ini(s: Scanner) {
  while (!s.done) {
    // inicio de linha
    s.take('', /\s+/y);
    if (s.take('c', /[#;][^\n]*/y) || s.take('k', /\[[^\]\n]*\]/y)) continue;
    s.take('k', /export(?=[ \t])/y);
    s.take('', /[ \t]+|(?:- +)+/y);
    // chave = valor, ou "chave: valor" do YAML
    if (s.take('b', /[^\s=:"'#]+(?=[ \t]*=|:(?:\s|$))/y)) {
      s.take('', /[ \t]+/y);
      s.take('o', /[=:]/y);
    }
    while (!s.done && !s.is('\n')) {
      if (!s.take('', /[^"'$\n]+/y) && !s.take('v', /\$\{[^}\n]{0,200}\}|\$[A-Za-z_]\w*/y) && !s.take('s', /"(?:[^"\\\n]|\\.)*"|'[^'\n]*'/y)) s.emit('', 1);
    }
  }
}

function text(s: Scanner) {
  while (!s.done) if (!s.take('', /[^$]+/y) && !s.take('v', TEMPLATE_VARIABLE)) s.emit('', 1);
}

const LANGS: Record<CodeLang, (s: Scanner) => void> = { bash, powershell, cmd, json, ini, text };

/** HTML seguro (tudo escapado) do codigo com as cores. */
export function highlight(source: string, lang: CodeLang): string {
  const src = source.replace(/\r\n?/g, '\n');
  if (src.length > MAX_LENGTH) return esc(src);
  const s = new Scanner(src);
  LANGS[lang](s);
  return s.html();
}

/** Linguagem do script de uma acao shell. Vazio = padrao do sistema (bash no Linux, pwsh no Windows): decide pelo texto. */
export function shellLang(shell: string | null | undefined, script: string): CodeLang {
  if (shell === 'pwsh') return 'powershell';
  if (shell === 'cmd') return 'cmd';
  if (!shell && /\$env:|^\s*\$\w+\s*=|(?:^|[|;({=]\s*)[A-Z][a-z]+-[A-Z][A-Za-z]+\b/m.test(script)) return 'powershell';
  return 'bash';
}

/** Linguagem de um arquivo sem nome (variavel do tipo arquivo). */
export function fileLang(content: string): CodeLang {
  if (/^\s*(?:\{|\[\s*(?:["{[\]\d-]|true|false|null))/.test(content)) return 'json';
  if (/^#!.*sh\b/.test(content)) return 'bash';
  return /^-----BEGIN /m.test(content) ? 'text' : 'ini';
}
