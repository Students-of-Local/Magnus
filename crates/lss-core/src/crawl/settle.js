(async () => {
  // Do not interact with the page. Wait for a stable visible article, not
  // network idle (analytics and live sockets can remain active forever).
  const deadline = performance.now() + 2500;
  let previous, repeats = 0;
  for (let i = 0; i <= 25; i++) {
    const visible = node => !node.closest('[hidden],[aria-hidden="true" i]') &&
      (!node.checkVisibility || node.checkVisibility({opacityProperty: true, visibilityProperty: true}));
    const first = (selector, parent = document) => Array.from(parent.querySelectorAll(selector)).find(visible);
    const main = first("main, [role=main]");
    const root = (main && first("article", main)) || main || first("article") ||
      first("#__next, #__nuxt, #root, #app, app-root") || document.body;
    const text = (root?.innerText || "").trim();
    const pending = !text || (text.length <= 256 && /^(?:(?:please |you (?:need to |must ))?enable javascript|this site requires javascript)(?:[ .!]|$)/i.test(text)) ||
      /^(loading(?: article| content| page| data)?|please wait|initializing|chargement|cargando|読み込み中|加载中)[\s.!…]*$/i.test(text) ||
      root.closest('[aria-busy="true" i]') || first('[aria-busy="true" i]', root);
    repeats = !pending && text === previous ? repeats + 1 : 0;
    if (repeats >= 2 || performance.now() >= deadline || i === 25) break;
    previous = pending ? undefined : text;
    await new Promise(resolve => setTimeout(resolve, Math.min(100, deadline - performance.now())));
  }
  return document.documentElement.outerHTML;
})()
