<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<svelte:head><title>Account · BBSBOX</title></svelte:head>

<h1>Account</h1>
<dl class="readout">
  <dt>Signed in as</dt><dd>__BBSBOX_USERNAME__</dd>
  <dt>Role</dt><dd>__BBSBOX_ROLE__</dd>
</dl>
<section class="panel">
  <h2>Your stuff</h2>
  <ul class="menu">
    <li><a href="/account/profile/">Edit your profile</a> <span class="hint">What neighbors see about you in the directory.</span></li>
    <li><a href="/mail/">Mailbox</a> <span class="hint">Private messages with other accounts on this node.</span></li>
    <li><a href="/feeds/">Your feed</a> <span class="hint">Short updates from you and the people you follow.</span></li>
    <li><a href="/events/calendar/">Your calendar</a> <span class="hint">Events you are going to or hosting.</span></li>
  </ul>
</section>
__BBSBOX_SYSOP_LINK__
<form class="signout" action="/account/sign-out/" method="post">
  <input type="hidden" name="csrf" value="__BBSBOX_CSRF__">
  <button type="submit">Sign out</button>
</form>
