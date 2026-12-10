<script lang="ts">
  import BackupPanel from '../lib/components/config/BackupPanel.svelte';
  import GameConfigForm from '../lib/components/config/GameConfigForm.svelte';
</script>

<section class="space-y-6" aria-label="全域設定">
  <GameConfigForm />
  <BackupPanel />
</section>
