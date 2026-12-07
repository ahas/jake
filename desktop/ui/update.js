// The window's top bar offers the update the app keeps (docs/desktop.md, 「Updating quietly」): shown as soon as one
// is downloaded and checked, and pressed, it installs it now and the app starts again on it. Both bundled pages, the
// remote controller's and the all-in-one's, load it beside their own script.

(() => {
  // How often the app is asked again: an update is kept within this long of its download ending.
  const READ_EVERY_MS = 5000;
  const LABEL = "업데이트 있음";
  const INSTALLING = "업데이트하는 중";

  const button = document.getElementById("update");
  const call = (command) => window.__TAURI_INTERNALS__.invoke(command);
  let installing = false;

  function offer(version) {
    button.hidden = !version;
    if (!version) return;
    const tip = `${version} 버전을 설치하고 앱을 다시 시작합니다.`;
    button.title = tip;
    button.setAttribute("aria-label", `${LABEL}: ${tip}`);
  }

  async function read() {
    if (installing) return;
    try {
      offer((await call("update")).version);
    } catch {
      // An app that answers no update, or answers before its state is managed, offers none.
      offer(null);
    }
  }

  button.addEventListener("click", async () => {
    installing = true;
    button.disabled = true;
    button.setAttribute("aria-busy", "true");
    button.textContent = INSTALLING;
    try {
      // The app answers before it stops what it runs, installs and starts again; the page ends with it.
      await call("install_update");
    } catch {
      // Nothing was kept after all: the bar shows what the app keeps now.
      installing = false;
      button.disabled = false;
      button.removeAttribute("aria-busy");
      button.textContent = LABEL;
      read();
    }
  });

  read();
  setInterval(read, READ_EVERY_MS);
})();
