// Metadados dos tipos de integracao: nome, icone, cor e resumo para a lista.
import type { Integration, IntegrationKind } from '@/api/types';
import type { IconName } from '@/lib/icons';

export interface KindMeta {
  label: string;
  desc: string;
  icon: IconName;
  color: string;
}

export const KINDS: Record<IntegrationKind, KindMeta> = {
  ssh: { label: 'SSH / SFTP', desc: 'Servidor remoto', icon: 'terminal', color: '#2f6f5e' },
  ftp: { label: 'FTP / FTPS', desc: 'Envio de arquivos', icon: 'folder', color: '#0e7490' },
  smtp: { label: 'E-mail SMTP', desc: 'Envio de e-mails', icon: 'bell', color: '#c27c0e' },
  teams: { label: 'Microsoft Teams', desc: 'Webhook do canal', icon: 'users', color: '#5b5fc7' },
  telegram: { label: 'Telegram', desc: 'Bot e chat', icon: 'zap', color: '#2a9fd6' },
  discord: { label: 'Discord', desc: 'Webhook do canal', icon: 'activity', color: '#6d6fe0' },
  slack: { label: 'Slack', desc: 'Webhook do canal', icon: 'layers', color: '#b0338c' },
  webhook: { label: 'Webhook HTTP', desc: 'Chamada a uma API', icon: 'external', color: '#e2701b' },
};

export const KIND_ORDER: IntegrationKind[] = ['ssh', 'ftp', 'smtp', 'teams', 'telegram', 'discord', 'slack', 'webhook'];

/** Resumo de uma linha mostrado no cartao da lista. */
export function summary(i: Integration): string {
  const s = i.settings;
  switch (i.kind) {
    case 'ssh':
      return `${s.username || '?'}@${s.host || '?'}:${s.port || '22'}`;
    case 'ftp':
      return `${s.username || '?'}@${s.host || '?'}:${s.port || (s.tls === 'implicit' ? '990' : '21')} · ${s.tls === 'none' ? 'sem TLS' : s.tls === 'implicit' ? 'TLS implícito' : 'TLS explícito'}`;
    case 'smtp':
      return [s.host ? `${s.host}:${s.port || '587'}` : '', s.from ? `remetente ${s.from}` : ''].filter(Boolean).join(' · ') || '—';
    case 'telegram':
      return s.chat_id ? `Chat ${s.chat_id}` : '—';
    case 'webhook':
      return s.base_url || '—';
    default:
      return 'Webhook do canal';
  }
}
