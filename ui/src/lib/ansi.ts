// Texto com codigos ANSI (cores do git/composer etc.) -> HTML seguro (classes a-31, a-b ... do style.css).

export function esc(v: unknown): string {
  return String(v ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]!);
}

export function ansiHtml(text: string | null | undefined): string {
  const s = String(text ?? '');
  if (s.indexOf('\x1b') < 0) return esc(s);
  let out = '';
  let st: string[] = [];
  const parts = s.split(/\x1b\[([0-9;?]*)([A-Za-z])/);
  for (let i = 0; i < parts.length; i++) {
    const k = i % 3;
    if (k === 0) {
      if (parts[i]) out += st.length ? `<span class="${st.join(' ')}">${esc(parts[i])}</span>` : esc(parts[i]);
      continue;
    }
    if (k === 1 && parts[i + 1] === 'm') {
      for (const c of (parts[i] || '0').split(';').map(Number)) {
        if (c === 0) st = [];
        else if (c === 1) st.push('a-b');
        else if (c === 2) st.push('a-d');
        else if (c === 3) st.push('a-i');
        else if (c === 4) st.push('a-u');
        else if (c === 22) st = st.filter(x => x !== 'a-b' && x !== 'a-d');
        else if (c === 39) st = st.filter(x => !/^a-[39]\d$/.test(x));
        else if ((c >= 30 && c <= 37) || (c >= 90 && c <= 97)) {
          st = st.filter(x => !/^a-[39]\d$/.test(x));
          st.push('a-' + c);
        }
      }
    }
    if (k === 1) i++; // pula a letra do comando
  }
  return out;
}

export const stripAnsi = (t: string | null | undefined) => String(t ?? '').replace(/\x1b\[[0-9;?]*[A-Za-z]/g, '');
