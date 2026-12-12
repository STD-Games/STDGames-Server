// STDGames admin panel: uploads a build folder straight to gamefetch.
//
// The server signs a ticket for one upload; files go to gamefetch in 8 MiB
// chunks (PUT with Content-Range). HEAD tells how much of a file gamefetch
// already has, so an upload resumes after a drop or a reload: the ticket is
// kept in sessionStorage until it is finished.
(function () {
  "use strict";

  var CHUNK = 8 * 1024 * 1024;

  document.addEventListener("DOMContentLoaded", function () {
    var form = document.getElementById("upload");
    if (!form) {
      return;
    }
    var game = form.getAttribute("data-game");
    var storageKey = "stdg-upload:" + game;
    var status = document.getElementById("upload-status");
    var progress = document.getElementById("upload-progress");
    var resume = document.getElementById("upload-resume");
    var button = form.querySelector("button");
    button.disabled = false;

    function say(text) { status.textContent = text; }

    function saved() {
      try {
        var s = JSON.parse(window.sessionStorage.getItem(storageKey));
        if (s && s.expiry * 1000 > Date.now() + 60000) {
          return s;
        }
      } catch (e) { /* no or bad entry: start over */ }
      window.sessionStorage.removeItem(storageKey);
      return null;
    }

    var pending = saved();
    if (pending) {
      resume.hidden = false;
      resume.textContent = "An upload of version " + pending.version +
        " was interrupted. Pick the same folder with the same version to resume it.";
      form.elements.version.value = pending.version;
    }

    // The path of a file inside the picked folder, each segment encoded.
    function relativePath(file) {
      var parts = (file.webkitRelativePath || file.name).split("/");
      if (parts.length > 1) {
        parts.shift();
      }
      return parts;
    }

    async function ticketFor(version) {
      var s = saved();
      if (s && s.version === version) {
        return s;
      }
      var response = await fetch(form.getAttribute("data-ticket"), {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({ version: version })
      });
      if (!response.ok) {
        throw new Error("the server refused the upload (" + response.status + ")");
      }
      s = await response.json();
      s.version = version;
      window.sessionStorage.setItem(storageKey, JSON.stringify(s));
      return s;
    }

    async function offsetOf(url, auth) {
      var response = await fetch(url, { method: "HEAD", headers: { Authorization: auth } });
      if (!response.ok) {
        throw new Error("HEAD " + response.status);
      }
      return parseInt(response.headers.get("Upload-Offset") || "0", 10);
    }

    async function sendFile(ticket, file, done, total) {
      var auth = "Ticket " + ticket.ticket;
      var url = ticket.url + "/files/" + relativePath(file).map(encodeURIComponent).join("/");
      var offset = await offsetOf(url, auth);
      if (file.size === 0 && offset === 0) {
        var empty = await fetch(url, {
          method: "PUT",
          headers: { Authorization: auth, "Content-Range": "bytes */0" },
          body: new Blob([])
        });
        if (!empty.ok) {
          throw new Error(file.name + ": " + empty.status);
        }
      }
      while (offset < file.size) {
        var end = Math.min(offset + CHUNK, file.size);
        var response = await fetch(url, {
          method: "PUT",
          headers: {
            Authorization: auth,
            "Content-Range": "bytes " + offset + "-" + (end - 1) + "/" + file.size
          },
          body: file.slice(offset, end)
        });
        if (response.status === 409) {
          // gamefetch has another size: carry on from there.
          offset = parseInt(response.headers.get("Upload-Offset") || "0", 10);
          continue;
        }
        if (!response.ok) {
          throw new Error(relativePath(file).join("/") + ": " + response.status);
        }
        offset = parseInt(response.headers.get("Upload-Offset") || String(end), 10);
        progress.value = (done + offset) / total;
      }
    }

    form.addEventListener("submit", async function (event) {
      event.preventDefault();
      var version = form.elements.version.value;
      var files = Array.prototype.slice.call(form.elements.folder.files);
      if (files.length === 0) {
        say("Pick a folder first.");
        return;
      }
      var total = files.reduce(function (n, f) { return n + f.size; }, 0) || 1;
      button.disabled = true;
      progress.hidden = false;
      progress.value = 0;
      try {
        var ticket = await ticketFor(version);
        var done = 0;
        for (var i = 0; i < files.length; i++) {
          say("Uploading " + (i + 1) + "/" + files.length + ": " + relativePath(files[i]).join("/"));
          await sendFile(ticket, files[i], done, total);
          done += files[i].size;
          progress.value = done / total;
        }
        say("Finishing…");
        var finish = await fetch(ticket.url + "/finish", {
          method: "POST",
          headers: { Authorization: "Ticket " + ticket.ticket, "Content-Type": "application/json" },
          body: JSON.stringify({
            files: files.map(function (f) {
              return { path: relativePath(f).join("/"), size: f.size };
            })
          })
        });
        if (!finish.ok) {
          var detail = "";
          try { detail = (await finish.json()).error || ""; } catch (e) { /* not JSON */ }
          throw new Error("finish " + finish.status + " " + detail);
        }
        var result = await finish.json();
        window.sessionStorage.removeItem(storageKey);
        say("Uploaded as import " + result.import + ". Reloading…");
        window.location.reload();
      } catch (error) {
        say("Upload stopped: " + error.message + ". Submit again to resume.");
      } finally {
        button.disabled = false;
      }
    });
  });
})();
