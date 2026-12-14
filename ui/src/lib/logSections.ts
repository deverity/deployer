import { stripAnsi } from './ansi';

export type LogFilter = 'all' | 'errors' | 'warnings';

interface LogInput {
  seq: number;
  stream: string;
  text: string;
}

interface LogBlock {
  id: number;
  title: string | null;
}

type LogPlacement =
  | { kind: 'end'; block: null }
  | { kind: 'group'; block: LogBlock }
  | { kind: 'row'; block: LogBlock; severity: Exclude<LogFilter, 'all'> | null };

const groupPrefix = '::group::';
const endPrefix = '::endgroup::';
const warning = /\b(warn|warning|aviso|deprecated)\b/i;

/** Places one line using only the current block, across pages and live events. */
export function placeLogLine(line: LogInput, current: LogBlock | null): LogPlacement {
  if (line.text.startsWith(groupPrefix)) {
    return { kind: 'group', block: { id: line.seq, title: line.text.slice(groupPrefix.length).trim() } };
  }
  if (line.text.startsWith(endPrefix)) return { kind: 'end', block: null };

  const severity = line.stream === 'err' ? 'errors'
    : line.stream === 'out' && warning.test(stripAnsi(line.text)) ? 'warnings' : null;
  return { kind: 'row', block: current ?? { id: line.seq, title: null }, severity };
}

