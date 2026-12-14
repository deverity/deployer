<script setup lang="ts">
import { ICONS, type IconName } from '@/lib/icons';
// cls: classes extras do style.css (sm, lg, muted, chev ...)
defineProps<{ name: IconName; cls?: string }>();
</script>

<template>
  <svg class="i" :class="cls" viewBox="0 0 24 24" aria-hidden="true" v-html="ICONS[name]" />
</template>
