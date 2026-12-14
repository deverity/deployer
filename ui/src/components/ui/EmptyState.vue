<script setup lang="ts">
import type { IconName } from '@/lib/icons';
import AppIcon from './AppIcon.vue';
// O slot padrao recebe o botao/link de acao (opcional).
defineProps<{ icon: IconName; title: string; text?: string }>();
</script>

<template>
  <div class="empty">
    <div class="art"><AppIcon :name="icon" /></div>
    <h3>{{ title }}</h3>
    <p>{{ text }}</p>
    <slot />
  </div>
</template>
