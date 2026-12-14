<script setup lang="ts">
import { onMounted } from 'vue';
import { useSessionStore } from '@/stores/session';
import AppShell from '@/layout/AppShell.vue';
import AuthScreen from '@/views/AuthScreen.vue';
import SetupWizard from '@/views/SetupWizard.vue';
import EmptyState from '@/components/ui/EmptyState.vue';
import ToastHost from '@/components/ui/ToastHost.vue';
import ConfirmHost from '@/components/ui/ConfirmHost.vue';

const session = useSessionStore();
onMounted(() => session.init());
</script>

<template>
  <AppShell v-if="session.mode === 'app'" />
  <AuthScreen v-else-if="session.mode === 'login'" mode="login" />
  <SetupWizard v-else-if="session.mode === 'setup'" />
  <main v-else-if="session.mode === 'down'" class="main">
    <div class="page"><EmptyState icon="alert" title="Servidor indisponível" :text="session.downMessage" /></div>
  </main>
  <main v-else class="main"><div class="page"><div class="loading"><span class="spin" /></div></div></main>
  <ToastHost />
  <ConfirmHost />
</template>
