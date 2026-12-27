(() => {
  const root = document.documentElement;
  const systemTheme = matchMedia('(prefers-color-scheme: dark)');
  const themeToggle = document.querySelector('[data-theme-toggle]');
  try {
    const saved = localStorage.getItem('cito-theme');
    if (!root.dataset.theme && (saved === 'light' || saved === 'dark')) root.dataset.theme = saved;
  } catch { /* The system palette still works without storage. */ }
  const theme = () => root.dataset.theme || (systemTheme.matches ? 'dark' : 'light');
  if (themeToggle) {
    const labelTheme = () => {
      themeToggle.textContent = theme() === 'dark' ? 'Light mode' : 'Dark mode';
    };
    labelTheme();
    themeToggle.hidden = false;
    systemTheme.addEventListener('change', labelTheme);
    themeToggle.addEventListener('click', () => {
      root.dataset.theme = theme() === 'dark' ? 'light' : 'dark';
      try { localStorage.setItem('cito-theme', root.dataset.theme); } catch { /* Optional persistence. */ }
      labelTheme();
    });
  }

  const stepper = document.querySelector('[data-workflow]');
  if (stepper) {
    const steps = [
      // Each pair describes a node's badge and the next event for that node.
      [
        ['Sending', 'Hands off the analysis without uploading local files'],
        ['Woken', 'Pi wakes on Mac Studio to inspect the report'],
        ['Standing by', 'Available in Mac Inbox or paired Telegram'],
      ],
      [
        ['Waiting', 'Can receive the summary once Pi is done'],
        ['Asking @alice', 'Waits for a pricing decision before regenerating charts'],
        ['New question', 'The question reaches Mac Inbox and Telegram'],
      ],
      [
        ['Subscribed', 'Can receive the summary via a configured webhook'],
        ['Woken', 'Pi receives your reply in the original session'],
        ['Replied', 'Your answer routes to the exact Pi session'],
      ],
    ];
    const links = [...stepper.querySelectorAll('.signal-nav a')];
    const nodes = [...stepper.querySelectorAll('.node-card')];
    const panels = links.map(link => document.getElementById(link.hash.slice(1)));
    const actions = [...stepper.querySelectorAll('.step-next')];

    function showStep() {
      const index = Math.max(0, links.findIndex(link =>
        location.hash === link.hash || location.hash === `#${link.id}`));
      stepper.dataset.step = panels[index].dataset.workflowStep;
      links.forEach((link, i) => {
        if (i === index) link.setAttribute('aria-current', 'step');
        else link.removeAttribute('aria-current');
        if (i === index) panels[i].removeAttribute('aria-hidden');
        else panels[i].setAttribute('aria-hidden', 'true');
        actions[i].hidden = i !== index;
      });
      nodes.forEach((node, i) => {
        const [badge, note] = steps[index][i];
        node.querySelector('.node-badge').textContent = badge;
        node.querySelector('.msg-subnote').textContent = note;
      });
    }

    for (const link of [...links, ...actions]) {
      link.addEventListener('click', event => {
        if (event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
        event.preventDefault();
        if (location.hash !== link.hash) history.pushState(null, '', link.hash);
        showStep();
        // Continuation hides the activated link; put focus on the new trace instead.
        if (actions.includes(link)) document.getElementById(link.hash.slice(1)).focus();
      });
    }
    window.addEventListener('hashchange', showStep);
    window.addEventListener('popstate', showStep);
    showStep();
  }

  const demo = document.querySelector('[data-reply-demo]');
  if (demo) {
    const button = demo.querySelector('[data-demo-reply]');
    const status = demo.querySelector('[data-demo-status]');
    const waiting = status.textContent;
    button.hidden = false;
    button.addEventListener('click', () => {
      const sent = demo.dataset.reply !== 'sent';
      demo.dataset.reply = sent ? 'sent' : 'ready';
      button.textContent = sent ? 'Replay demo' : 'Reply & Wake';
      status.textContent = sent ? 'Demo: Reply delivered. The original Pi session woke.' : waiting;
    });
  }

  const outlineLinks = [...document.querySelectorAll('.docs-toc a[href^="#"], .toc-compact a[href^="#"]')];
  if (outlineLinks.length) {
    const headings = [...new Set(outlineLinks.map(link => document.getElementById(link.hash.slice(1))))];
    let current;
    function updateOutline() {
      // Use the same reading line as native fragment navigation, below the sticky chrome.
      const readingLine = parseFloat(getComputedStyle(root).scrollPaddingTop) + 1;
      const last = headings.at(-1);
      const atEnd = scrollY + root.clientHeight >= root.scrollHeight - 1;
      const heading = atEnd && last.getBoundingClientRect().top < root.clientHeight ? last :
        headings.findLast(item => item.getBoundingClientRect().top <= readingLine) ?? headings[0];
      if (heading === current) return;
      current = heading;
      for (const link of outlineLinks) {
        if (link.hash === `#${heading.id}`) link.setAttribute('aria-current', 'location');
        else link.removeAttribute('aria-current');
      }
    }
    // Observe scrolling without rewriting fragments or stealing focus from the reader.
    window.addEventListener('scroll', updateOutline, {passive: true});
    for (const event of ['resize', 'hashchange', 'pageshow']) window.addEventListener(event, updateOutline);
    for (const link of outlineLinks) link.addEventListener('click', event => {
      if (event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      // Let fragment navigation place focus on the target even after the disclosure closes.
      document.getElementById(link.hash.slice(1)).tabIndex = -1;
      const compact = link.closest('.toc-compact');
      if (compact) compact.open = false;
    });
    updateOutline();
  }
})();
