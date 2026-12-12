<script setup lang="ts">
import { nextTick, onMounted, onUnmounted, ref } from "vue";
import Icon, { type IconName } from "./Icon.vue";

export interface MenuItem {
  id: string;
  label: string;
  icon?: IconName;
  danger?: boolean;
  separatorBefore?: boolean;
}

const props = defineProps<{ items: MenuItem[]; x: number; y: number }>();
const emit = defineEmits<{ select: [id: string]; close: [] }>();

const menu = ref<HTMLElement>();
const pos = ref({ left: props.x, top: props.y });
const active = ref(0);

function onKey(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    emit("close");
  } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    e.stopPropagation();
    const n = props.items.length;
    active.value = (active.value + (e.key === "ArrowDown" ? 1 : n - 1)) % n;
  } else if (e.key === "Enter") {
    e.preventDefault();
    e.stopPropagation();
    emit("select", props.items[active.value].id);
  }
}

function onOutside(e: MouseEvent) {
  if (!menu.value?.contains(e.target as Node)) emit("close");
}

const close = () => emit("close");

onMounted(async () => {
  await nextTick();
  // Keep the menu inside the window.
  const r = menu.value!.getBoundingClientRect();
  pos.value = {
    left: Math.max(4, Math.min(props.x, window.innerWidth - r.width - 4)),
    top: Math.max(4, Math.min(props.y, window.innerHeight - r.height - 4)),
  };
  window.addEventListener("keydown", onKey, true);
  window.addEventListener("mousedown", onOutside, true);
  window.addEventListener("blur", close);
  window.addEventListener("resize", close);
});
onUnmounted(() => {
  window.removeEventListener("keydown", onKey, true);
  window.removeEventListener("mousedown", onOutside, true);
  window.removeEventListener("blur", close);
  window.removeEventListener("resize", close);
});
</script>

<template>
  <Teleport to="body">
    <div ref="menu" class="menu" role="menu" :style="{ left: `${pos.left}px`, top: `${pos.top}px` }" @contextmenu.prevent>
      <template v-for="(item, i) in items" :key="item.id">
        <div v-if="item.separatorBefore" class="sep" role="separator" />
        <button
          role="menuitem"
          class="item"
          :class="{ active: i === active, danger: item.danger }"
          @mouseenter="active = i"
          @click="emit('select', item.id)"
        >
          <Icon v-if="item.icon" :name="item.icon" :size="14" />
          <span>{{ item.label }}</span>
        </button>
      </template>
    </div>
  </Teleport>
</template>

<style scoped>
.menu {
  position: fixed;
  z-index: 120;
  min-width: 190px;
  padding: var(--s-1);
  background: var(--bg-elevated);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-popover);
  animation: pop var(--dur-fast) var(--ease);
}
.item {
  display: flex;
  align-items: center;
  gap: var(--s-2);
  width: 100%;
  height: var(--h-md);
  padding: 0 var(--s-2);
  border: 0;
  border-radius: var(--r-md);
  background: transparent;
  color: var(--text);
  font-size: var(--fs-md);
  text-align: left;
  cursor: default;
}
.item.active {
  background: var(--bg-control-hover);
}
.item.danger {
  color: var(--danger);
}
.item.danger.active {
  background: var(--danger-soft);
}
.sep {
  height: 1px;
  margin: var(--s-1) var(--s-2);
  background: var(--border);
}
@keyframes pop {
  from {
    opacity: 0;
    transform: scale(0.97);
  }
}
</style>
