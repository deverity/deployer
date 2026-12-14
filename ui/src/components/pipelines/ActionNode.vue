<script setup lang="ts">
import type { ActionKind } from '@/api/types';
// No redondo da linha do tempo / seletor de tipo de acao.
defineProps<{ kind: ActionKind }>();
const PLANE_SVG = '<svg viewBox="0 0 24 24" aria-hidden="true"><path fill="#fff" d="M21.9 3.4 2.7 10.8c-.9.4-.9 1.2-.2 1.4l4.9 1.5 1.9 5.8c.2.6.4.8.9.8.4 0 .6-.2.9-.4l2.3-2.2 4.8 3.5c.9.5 1.5.2 1.8-.8l3.2-15.1c.3-1.3-.5-1.9-1.4-1.5zM8.5 13.2l9.3-5.9c.4-.3.8-.1.5.2l-7.6 6.9-.3 3.2z"/></svg>';
const S = (body: string) => '<svg viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + body + '</svg>';
const SVG: Record<string, string> = {
  copy: S('<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>'),
  ssh: S('<rect x="3" y="4" width="18" height="16" rx="2.5"/><path d="M7 9.5l3 2.5-3 2.5M12.5 15h4.5"/>'),
  sftp: S('<path d="M3 8a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><path d="M12 16v-5M9.5 13l2.5-2.5 2.5 2.5"/>'),
  ftp: S('<path d="M3 8a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><path d="M12 16v-5M9.5 13l2.5-2.5 2.5 2.5"/>'),
  email: S('<rect x="3" y="5" width="18" height="14" rx="2.5"/><path d="M3.5 7.5 12 13l8.5-5.5"/>'),
  webhook: S('<path d="M13 3 5 13.5h6L10 21l8-10.5h-6z"/>'),
  discord: S('<path d="M7 7.5c3.3-1.3 6.7-1.3 10 0 1.6 2.6 2.4 5.3 2.4 8-1.2 1-2.5 1.6-3.8 1.9l-.9-1.6M7 7.5c-1.6 2.6-2.4 5.3-2.4 8 1.2 1 2.5 1.6 3.8 1.9l.9-1.6"/><circle cx="9.3" cy="12.5" r="1" fill="#fff"/><circle cx="14.7" cy="12.5" r="1" fill="#fff"/>'),
  slack: S('<path d="M9 4v16M15 4v16M4 9h16M4 15h16"/>'),
  approval: S('<path d="M5 12.5l4.5 4.5L19 7.5"/>'),
  early_exit: S('<path d="M5 21V4h11l-1.5 4L16 12H5"/>'),
};
</script>

<template>
  <div v-if="kind === 'teams'" class="node teams">T</div>
  <div v-else-if="kind === 'telegram'" class="node telegram" v-html="PLANE_SVG" />
  <div v-else-if="SVG[kind]" class="node" :class="kind" v-html="SVG[kind]" />
  <div v-else class="node">&gt;_</div>
</template>

<style>
.node.ssh { background: #14532d; }
.node.sftp { background: #0f766e; }
.node.ftp { background: #0e7490; }
.node.copy { background: #0369a1; }
.node.email { background: #d97706; }
.node.webhook { background: #7c3aed; }
.node.discord { background: #5865F2; }
.node.slack { background: #4A154B; }
.node.approval { background: var(--accent); }
.node.early_exit { background: #475569; }
</style>
