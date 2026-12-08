<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<svelte:head><title>Site settings · BBSBOX</title></svelte:head>

<h1>Site settings</h1>
<p class="back"><a href="/account/">Account</a></p>
<p class="lede">What visitors see on the home page, and the order of the first menu items.</p>
<p role="status">__BBSBOX_SITE_STATUS__</p>
<section class="panel">
  <h2>Home page</h2>
  <form action="/settings/site/" method="post">
    <input type="hidden" name="revision" value="__BBSBOX_SITE_REVISION__">
    <input type="hidden" name="csrf" value="__BBSBOX_CSRF__">
    <label>Welcome message <span class="hint">A short greeting shown under the node name. Up to 1024 characters.</span><textarea name="welcome" rows="5" maxlength="1024">__BBSBOX_MESSAGE__</textarea></label>
    <label>Welcome text art <span class="hint">ASCII art drawn in a fixed-width font on the home page. Up to 2048 characters. Leave empty to show the BBSBOX logo.</span><textarea name="artwork" rows="6" maxlength="2048" spellcheck="false">__BBSBOX_ART__</textarea></label>
    <label>Menu order <span class="hint">Order of the Home, Account and Status links at the start of the top menu.</span><select name="menu">__BBSBOX_MENU_OPTIONS__</select></label>
    <button type="submit">Save site settings</button>
  </form>
</section>
