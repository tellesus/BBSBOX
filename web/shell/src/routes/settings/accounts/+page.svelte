<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<svelte:head><title>Create account · BBSBOX</title></svelte:head>

<h1>Create account</h1>
<p class="back"><a href="/account/">Account</a></p>
<p class="lede">Make an account for a neighbor. Give them the username and first password in person.</p>
<p class="error" role="status">__BBSBOX_ACCOUNT_STATUS__</p>
<section class="panel">
  <h2>New account</h2>
  <form action="/settings/accounts/" method="post">
    <input type="hidden" name="csrf" value="__BBSBOX_CSRF__">
    <label>Username <span class="hint">Up to 32 characters. This is how they sign in and how others see them.</span><input name="username" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="32" required></label>
    <label>First password <span class="hint">At least 15 characters. A short sentence is easy to share and remember.</span><input type="password" name="password" autocomplete="new-password" minlength="15" maxlength="1024" required></label>
    <label>Role <span class="hint">Members use the board. SysOps can also change settings, make accounts and manage every area.</span><select name="role"><option value="member">Member</option><option value="sysop">SysOp</option></select></label>
    <button type="submit">Create account</button>
  </form>
</section>
