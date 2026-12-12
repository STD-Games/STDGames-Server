// STDGames admin panel: optional enhancements. Every page works without it.
(function () {
  "use strict";

  // Forms with data-confirm ask first.
  document.addEventListener("submit", function (event) {
    var form = event.target;
    var question = form.getAttribute && form.getAttribute("data-confirm");
    if (question && !window.confirm(question)) {
      event.preventDefault();
    }
  }, true);

  // The TOML editor: CodeMirror over the textarea, which it keeps in sync.
  document.addEventListener("DOMContentLoaded", function () {
    var textarea = document.getElementById("editor");
    if (!textarea || typeof window.CodeMirror !== "function") {
      return;
    }
    var editor = window.CodeMirror.fromTextArea(textarea, {
      mode: "toml",
      lineNumbers: true,
      indentUnit: 4,
      lineWrapping: false,
      extraKeys: {
        "Ctrl-S": function () { textarea.form.requestSubmit(); },
        "Cmd-S": function () { textarea.form.requestSubmit(); }
      }
    });
    var error = document.getElementById("toml-error");
    if (error) {
      var line = parseInt(error.getAttribute("data-line"), 10) - 1;
      if (line >= 0) {
        editor.addLineClass(line, "background", "toml-error-line");
        editor.setCursor({ line: line, ch: 0 });
        editor.scrollIntoView({ line: line, ch: 0 }, 100);
      }
    }
  });
})();
