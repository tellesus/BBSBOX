// SPDX-License-Identifier: AGPL-3.0-or-later
// Deepwell page. Compile with: tsc --strict --target ES2022 --lib ES2022,DOM games/demo/web/game.ts --outDir games/demo/assets
(() => {
  type Foe = { name: string; hp: number; max_hp: number; bell: boolean };
  type You = {
    name: string; level: number; xp: number; xp_next: number | null; hp: number; max_hp: number; gold: number;
    weapon: string; armor: string; potions: number; oil: number; depth: number; deepest: number; kills: number;
    bells: number; place: "town" | "well" | "fight"; foe: Foe | null; origins: string[];
  };
  type Offer = { name: string; price: number } | null;
  type GameState = {
    summary: string; you: You; log: string[]; news: { day: number; text: string }[];
    board: { name: string; level: number; deepest: number; bells: number; kills: number; you: boolean }[];
    delvers: number; bell: { season: number; hp: number; max_hp: number };
    shop: { weapon: Offer; armor: Offer; potion: number; inn: number };
    limits: { oil: number; depth: number; potions: number }; resets_at: number;
  };
  type Command = { command: string; action: string; arg?: string };
  type Memberships = { memberships: { name: string; kind: string; role: string }[]; next: number | null };
  type Button = { key: string; label: string; verb: string; arg?: string; enabled: boolean; title?: string };

  const $ = <T extends HTMLElement>(selector: string) => document.querySelector<T>(selector)!;
  const notice = $<HTMLParagraphElement>("#notice");
  const sheet = $<HTMLElement>("#sheet");
  const menu = $<HTMLDivElement>("#menu");
  const log = $<HTMLOListElement>("#log");
  const retry = $<HTMLButtonElement>("#retry");
  const descendForm = $<HTMLFormElement>("#descend-form");
  const depthSelect = $<HTMLSelectElement>("#depth");
  const nameForm = $<HTMLFormElement>("#name-form");
  const nameInput = $<HTMLInputElement>("#name");
  const passport = $<HTMLButtonElement>("#passport");
  const memberships = $<HTMLElement>("#memberships");
  const groups = $<HTMLUListElement>("#groups");
  const more = $<HTMLButtonElement>("#more-groups");
  let bearer: string | undefined;
  let current: GameState | undefined;
  let pending: Command | undefined;
  let busy = false;
  let groupCursor: number | null = null;
  let hotkeys = new Map<string, () => void>();
  class RejectedMove extends Error {}

  async function request<T>(path: string, input?: object): Promise<T> {
    const headers = new Headers();
    if (bearer) headers.set("Authorization", "Bearer " + bearer);
    if (input) headers.set("Content-Type", "application/json");
    const response = await fetch(path, { method: input ? "POST" : "GET", headers, credentials: "omit", body: input ? JSON.stringify(input) : undefined });
    if (!response.ok) {
      if (response.status === 401) bearer = undefined;
      const body = await response.json().catch(() => null);
      const message = body?.message ?? (response.status === 401 ? "Open the game again from BBSBOX." : "The game could not respond.");
      throw response.status < 500 ? new RejectedMove(message) : new Error(message);
    }
    return response.json();
  }

  function bar(value: number, max: number, kind = ""): HTMLSpanElement {
    const width = window.innerWidth < 520 ? 10 : 20;
    const filled = max > 0 ? Math.max(0, Math.min(width, Math.round((value / max) * width))) : 0;
    const span = document.createElement("span");
    span.className = "bar " + kind + (kind === "" && value * 3 < max ? " low" : "");
    const full = document.createElement("span");
    full.className = "full";
    full.textContent = "█".repeat(filled);
    const empty = document.createElement("span");
    empty.className = "empty";
    empty.textContent = "░".repeat(width - filled);
    span.append("[", full, empty, `] ${value}/${max}`);
    return span;
  }

  function set(selector: string, ...content: (string | Node)[]) {
    $(selector).replaceChildren(...content);
  }

  function dawn(resetsAt: number): string {
    const when = new Date(resetsAt * 1000);
    return when.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  }

  function buttons(state: GameState): Button[] {
    const you = state.you;
    const shop = state.shop;
    if (you.place === "fight") {
      return [
        { key: "a", label: "Attack", verb: "attack", enabled: true },
        { key: "t", label: `Tonic (${you.potions})`, verb: "potion", enabled: you.potions > 0 && you.hp < you.max_hp },
        { key: "f", label: "Flee", verb: "flee", enabled: true },
      ];
    }
    if (you.place === "well") {
      return [
        { key: "e", label: `Explore (1 oil)`, verb: "explore", enabled: you.oil > 0, title: you.oil > 0 ? undefined : "Your lantern is dry until dawn." },
        { key: "d", label: "Deeper", verb: "deeper", enabled: you.depth < state.limits.depth },
        { key: "t", label: `Tonic (${you.potions})`, verb: "potion", enabled: you.potions > 0 && you.hp < you.max_hp },
        { key: "c", label: "Climb to town", verb: "climb", enabled: true },
      ];
    }
    const list: Button[] = [];
    if (you.deepest <= 1) list.push({ key: "d", label: "Descend", verb: "descend", enabled: true });
    list.push({ key: "i", label: `Inn (${shop.inn}g)`, verb: "inn", enabled: you.hp < you.max_hp && you.gold >= shop.inn });
    list.push({ key: "t", label: `Tonic (${shop.potion}g)`, verb: "buy", arg: "potion", enabled: you.potions < state.limits.potions && you.gold >= shop.potion });
    if (shop.weapon) list.push({ key: "b", label: `${shop.weapon.name} (${shop.weapon.price}g)`, verb: "buy", arg: "weapon", enabled: you.gold >= shop.weapon.price });
    if (shop.armor) list.push({ key: "r", label: `${shop.armor.name} (${shop.armor.price}g)`, verb: "buy", arg: "armor", enabled: you.gold >= shop.armor.price });
    return list;
  }

  function label(text: string, key: string): (string | Node)[] {
    const at = text.toLowerCase().indexOf(key);
    if (at < 0) return [text];
    const mark = document.createElement("span");
    mark.className = "key";
    mark.textContent = text[at];
    return [text.slice(0, at), mark, text.slice(at + 1)];
  }

  function render() {
    const locked = !bearer || !current || busy || !!pending;
    retry.hidden = !pending || !bearer;
    retry.disabled = busy;
    hotkeys = new Map();
    if (!current) return;
    const state = current;
    const you = state.you;
    sheet.hidden = false;
    set("#who", `${you.name} · level ${you.level}`);
    set("#hp", bar(you.hp, you.max_hp));
    const oil = bar(you.oil, state.limits.oil, "oil");
    set("#oil", oil, you.oil === 0 ? ` · refills at dawn (${dawn(state.resets_at)})` : "");
    set("#xp", you.xp_next === null ? "Mastered" : bar(you.xp, you.xp_next, "xp"));
    const gold = document.createElement("span");
    gold.className = "gold";
    gold.textContent = `${you.gold}`;
    set("#gold", gold);
    set("#gear", `${you.weapon} / ${you.armor}`);
    set("#tonics", `${you.potions}/${state.limits.potions}`);
    set("#where", you.depth === 0 ? "Town" : `Depth ${you.depth} of ${state.limits.depth}` + (you.deepest > you.depth ? ` (deepest ${you.deepest})` : ""));
    const origins = $<HTMLParagraphElement>("#origins");
    origins.hidden = you.origins.length === 0;
    origins.textContent = you.origins.length ? `Passport branch: arrived from ${you.origins.length} other node${you.origins.length === 1 ? "" : "s"}.` : "";

    const foe = $<HTMLElement>("#foe");
    foe.hidden = !you.foe;
    if (you.foe) {
      set("#foe-name", you.foe.name);
      set("#foe-hp", bar(you.foe.hp, you.foe.max_hp, "foe"));
    }

    log.replaceChildren(...state.log.map(line => { const li = document.createElement("li"); li.textContent = line; return li; }));

    menu.replaceChildren(...buttons(state).map(item => {
      const button = document.createElement("button");
      button.type = "button";
      button.append(...label(item.label, item.key));
      button.disabled = locked || !item.enabled;
      if (item.title) button.title = item.title;
      const run = () => void move(item.verb, item.arg);
      button.addEventListener("click", run);
      if (!button.disabled) hotkeys.set(item.key, run);
      return button;
    }));

    descendForm.hidden = you.place !== "town" || you.deepest <= 1;
    if (!descendForm.hidden && depthSelect.options.length !== you.deepest) {
      depthSelect.replaceChildren(...Array.from({ length: you.deepest }, (_, i) => new Option(`${i + 1}`, `${i + 1}`)));
      depthSelect.value = `${you.deepest}`;
    }
    if (!descendForm.hidden && !locked) hotkeys.set("d", () => descendForm.requestSubmit());
    nameForm.hidden = you.place !== "town";
    passport.disabled = locked || you.place !== "town";
    if (!passport.disabled) hotkeys.set("w", () => void writePassport());

    set("#bell", `Season ${state.bell.season}. `, bar(state.bell.hp, state.bell.max_hp, "foe"));
    set("#news", ...state.news.map(item => {
      const li = document.createElement("li");
      const day = document.createElement("span");
      day.className = "day";
      day.textContent = new Date(item.day * 86400000).toLocaleDateString([], { month: "short", day: "numeric", timeZone: "UTC" });
      li.append(day, item.text);
      return li;
    }));
    set("#board", ...state.board.map((row, index) => {
      const tr = document.createElement("tr");
      if (row.you) tr.className = "you";
      for (const value of [`${index + 1}`, row.name, `${row.level}`, `${row.deepest}`, `${row.kills}`, `${row.bells}`]) {
        const td = document.createElement("td");
        td.textContent = value;
        tr.append(td);
      }
      return tr;
    }));
  }

  function show(error: unknown) {
    notice.textContent = error instanceof Error ? error.message : "The game could not respond.";
  }

  async function move(action?: string, arg?: string) {
    if (!bearer || busy) return;
    if (action) {
      const bytes = crypto.getRandomValues(new Uint8Array(16));
      pending = { command: Array.from(bytes, value => value.toString(16).padStart(2, "0")).join(""), action };
      if (arg !== undefined) pending.arg = arg;
    }
    if (!pending) return;
    busy = true;
    render();
    try {
      current = await request<GameState>("/game/v1/play", pending);
      pending = undefined;
      notice.textContent = "";
    } catch (error) {
      if (error instanceof RejectedMove) pending = undefined;
      show(error);
    } finally {
      busy = false;
      render();
    }
  }

  async function writePassport() {
    if (!bearer || busy || pending) return;
    busy = true;
    render();
    try {
      const signed = await request<{ export: string }>("/game/v1/passport", {});
      const file = new Blob([JSON.stringify(signed, null, 2)], { type: "application/json" });
      const link = document.createElement("a");
      link.href = URL.createObjectURL(file);
      link.download = `deepwell-${current?.you.name.replace(/[^A-Za-z0-9-]+/g, "-") ?? "delver"}.passport.json`;
      document.body.append(link);
      link.click();
      link.remove();
      window.setTimeout(() => URL.revokeObjectURL(link.href), 10000);
      notice.textContent = "Passport written. Give the file to another node's SysOp to import a copy of your delver.";
    } catch (error) {
      show(error);
    } finally {
      busy = false;
      render();
    }
  }

  async function refresh() {
    if (!bearer || busy || pending) return;
    try {
      const state = await request<GameState>("/game/v1/state");
      if (!busy && !pending) {
        current = state;
        render();
      }
    } catch (error) {
      show(error);
    }
  }

  async function loadGroups() {
    more.disabled = true;
    try {
      const page = await request<Memberships>("/game/v1/groups" + (groupCursor === null ? "" : "?before=" + groupCursor));
      for (const membership of page.memberships) {
        const row = document.createElement("li");
        row.textContent = `${membership.name} · ${membership.kind} · ${membership.role}`;
        groups.append(row);
      }
      memberships.hidden = groups.children.length === 0;
      groupCursor = page.next;
      more.hidden = groupCursor === null;
    } catch {
      // The worker and game controls remain available if the group read is busy.
    } finally {
      more.disabled = false;
    }
  }

  descendForm.addEventListener("submit", event => {
    event.preventDefault();
    void move("descend", depthSelect.value);
  });
  nameForm.addEventListener("submit", event => {
    event.preventDefault();
    const name = nameInput.value.trim();
    if (name) void move("name", name).then(() => { if (!notice.textContent) nameInput.value = ""; });
  });
  retry.addEventListener("click", () => void move());
  passport.addEventListener("click", () => void writePassport());
  more.addEventListener("click", () => void loadGroups());
  document.addEventListener("keydown", event => {
    if (event.ctrlKey || event.metaKey || event.altKey || event.repeat) return;
    const target = event.target as HTMLElement | null;
    if (target && (target.tagName === "INPUT" || target.tagName === "SELECT" || target.tagName === "TEXTAREA")) return;
    const run = hotkeys.get(event.key.toLowerCase());
    if (run) {
      event.preventDefault();
      run();
    }
  });

  const ticket = new URLSearchParams(location.hash.slice(1)).get("ticket");
  history.replaceState(null, "", location.pathname);
  if (!ticket) {
    notice.textContent = "Open the game from BBSBOX.";
    return;
  }
  void request<{ session: string; state: GameState }>("/game/v1/exchange", { ticket }).then(opened => {
    bearer = opened.session;
    current = opened.state;
    render();
    void loadGroups();
    window.setInterval(() => void refresh(), 4000);
  }).catch(show);
})();
