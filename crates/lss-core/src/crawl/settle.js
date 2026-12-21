(async () => {
  // Do not interact with the page. Wait for a stable visible article, not
  // network idle (analytics and live sockets can remain active forever).
  const deadline = performance.now() + 2500;
  let previous, repeats = 0;
  for (let i = 0; i <= 25; i++) {
    const root = document.querySelector("article") || document.querySelector("main, [role=main]") ||
      document.querySelector("#__next, #__nuxt, #root, #app, app-root") || document.body;
    const text = (root?.innerText || "").trim();
    const pending = !text || (text.length <= 256 && /enable javascript/i.test(text)) ||
      /^(loading(?: article| content| page| data)?|please wait|initializing|chargement|cargando|読み込み中|加载中)[\s.!…]*$/i.test(text) ||
      root.closest('[aria-busy="true" i]') || root.querySelector('[aria-busy="true" i]');
    repeats = !pending && text === previous ? repeats + 1 : 0;
    if (repeats >= 2 || performance.now() >= deadline || i === 25) break;
    previous = pending ? undefined : text;
    await new Promise(resolve => setTimeout(resolve, Math.min(100, deadline - performance.now())));
  }
  return document.documentElement.outerHTML;
})()
