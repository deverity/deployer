<script setup lang="ts">
import { onMounted, ref, watch } from 'vue';
import { useRoute } from 'vue-router';
import { useCatalogStore } from '@/stores/catalog';
import AppIcon from '@/components/ui/AppIcon.vue';
import AppSidebar from './AppSidebar.vue';

const catalog = useCatalogStore();
const route = useRoute();
const sideOpen = ref(false);

watch(() => route.fullPath, () => { sideOpen.value = false; });
onMounted(() => { catalog.refreshBase().then(catalog.loadLastRuns).catch(() => {}); });
</script>

<template>
  <div class="app">
    <header class="mobile-bar">
      <button class="btn icon ghost" aria-label="Menu" @click="sideOpen = !sideOpen"><AppIcon name="menu" /></button>
      <span class="brand-mini">Deployer</span>
    </header>
    <AppSidebar :class="{ open: sideOpen }" />
    <div class="scrim" @click="sideOpen = false" />
    <main class="main">
      <!-- key pela rota: trocar de tela monta a tela de novo (dados frescos, modais fechados) -->
      <RouterView :key="route.fullPath" />
    </main>
  </div>
</template>
