// The content window's own page: shows one page of this arcade in a sandboxed frame. main.rs checked the address
// (content_url_ok) before it opened the window; here it need only be this machine's.
(() => {
  const url = new URLSearchParams(location.search).get("page") || "";
  const frame = document.getElementById("page");
  if (!/^http:\/\/127\.0\.0\.1:\d+\/(content|app|ord|site)\//.test(url)) {
    frame.remove();
    document.getElementById("err").style.display = "flex";
    return;
  }
  frame.addEventListener("load", () => frame.focus());
  frame.src = url;
})();
