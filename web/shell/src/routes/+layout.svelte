<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  let { children } = $props();
</script>

<a class="skip" href="#main">Skip to content</a>
<header class="topbar">
  <div class="titlebar">
    <a class="brand" href="/">BBSBOX</a>
    <span class="node-name">__BBSBOX_SITE_NAME__</span>
  </div>
  <nav aria-label="Main">
    __BBSBOX_NAV__
  </nav>
</header>
<main id="main" tabindex="-1">
  <p id="shell-state" role="status" hidden></p>
  {@render children()}
</main>
<footer class="statusline">
  <div>
    <span>BBSBOX neighborhood node</span>
    <a href="/status/">Node status</a>
    <a href="/">Home</a>
  </div>
</footer>
