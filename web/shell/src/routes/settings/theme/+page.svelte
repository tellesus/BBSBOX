<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<svelte:head><title>Theme · BBSBOX</title></svelte:head>

<h1>Theme</h1>
<p class="back"><a href="/account/">Account</a></p>
<p class="lede">The four colors every page on this node is drawn with. Preview shows them only to you; Apply makes them live for everyone.</p>
<p role="status">__BBSBOX_THEME_STATUS__</p>
<section class="panel">
  <h2>Palette</h2>
  <form action="/settings/theme/preview/" method="post">
    <input type="hidden" name="revision" value="__BBSBOX_THEME_REVISION__">
    <input type="hidden" name="csrf" value="__BBSBOX_CSRF__">
    <label>Background <span class="hint">The screen color behind everything.</span><input type="color" name="background" value="__BBSBOX_BACKGROUND__" required></label>
    <label>Text <span class="hint">Body text. Must stand out clearly from the background.</span><input type="color" name="text" value="__BBSBOX_TEXT__" required></label>
    <label>Links and buttons <span class="hint">The main glow color: links, headings, buttons and frames.</span><input type="color" name="accent" value="__BBSBOX_ACCENT__" required></label>
    <label>Focus and notices <span class="hint">The second color: section titles, warnings and the keyboard focus ring.</span><input type="color" name="secondary" value="__BBSBOX_SECONDARY__" required></label>
    <div class="actions">
      <button type="submit">Preview</button>
      <button type="submit" formaction="/settings/theme/apply/">Apply</button>
      <button type="submit" formaction="/settings/theme/reset/">Restore default</button>
    </div>
  </form>
</section>
