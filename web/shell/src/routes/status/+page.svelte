<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<svelte:head><title>Node status · BBSBOX</title></svelte:head>

<h1>Node status</h1>
<p class="lede">A live readout from this BBSBOX node. Reload the page to check again.</p>
<dl class="readout">
  <dt>Status</dt><dd><span class="online">Online</span></dd>
  <dt>Node name</dt><dd>__BBSBOX_NODE_NAME__</dd>
  <dt>Software</dt><dd class="code">BBSBOX __BBSBOX_VERSION__</dd>
  <dt>Node ID</dt><dd class="code">__BBSBOX_NODE_ID__</dd>
</dl>
<p class="hint">The node ID is this box's permanent identity. Neighboring nodes use it to confirm they are talking to the same box. Programs can read the same details from <a href="/api/v1/node">/api/v1/node</a>.</p>
