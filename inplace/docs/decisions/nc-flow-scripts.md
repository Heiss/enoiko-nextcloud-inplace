---
type: Decision
title: Rules that run a command, also in an image without a shell
description: workflow_script as measured; off until the operator allows it, without the server's environment, and split into words here where there is no shell.
tags: [compatibility, security, container]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T00:47:00Z" }
---

# Context

Nextcloud's `workflow_script` runs a command when something happens to a
file that meets a rule's conditions (OCR, scans, exports). It uses the
conditions and the API of [automated tagging](nc-flow.md). Our
[image](scratch-runtime-image.md) is empty but for the server: it has no
shell and no program a command could start.

Measured on the reference (35.0.4, `workflow_script` 6.1.0), pinned by
`inplace/tests/nc-compat/test_flow_scripts.py`:

* Only administrators have such rules (operation
  `OCA\WorkflowScript\Operation`). A rule names the events it waits for.
* A new file is `postCreate` and `postWrite`, an overwritten one
  `postWrite`, a moved or renamed one `postRename` (once, also when both
  happen in one request), a copied one `postCopy` as well, a tagged one
  `assignTags`, once for all tags set together. `postTouch` never came.
* Of folders only the deletion starts a command, and then once, not for
  what is in it.
* `%e %i %a %o %n %f %x` stand for event, number, actor, owner, path, local
  file and old path. Each is put in as one quoted word; anything else after
  `%` stays. Files with `$(` or a backtick in the path are left out.
* The command runs from a background job, later than the change. One that
  needs `%f` does not run when the file is gone by then.

# Decision

* **Off until the operator allows it**:
  `ENOIKO_NEXTCLOUD_FLOW_SCRIPTS=true` in the server's environment, the
  counterpart of installing the app. An administrator of Enoiko can
  otherwise not run programs on the server, and a stolen administrator
  session should not be able to either. Without it such rules can be stored
  by the importer and are shown, but do nothing.
* **The image stays without a shell. Whoever wants commands brings the
  programs**, and with them the choice of what is there to run:
  * With a shell at `/bin/sh` (or `ENOIKO_NEXTCLOUD_FLOW_SHELL`) the line
    goes to it, exactly as on Nextcloud. For the scratch image that is a
    static busybox:

    ```dockerfile
    FROM enoiko-nc-dropin
    COPY --from=busybox:stable-musl /bin /bin
    COPY scripts /scripts
    ```

    Upstream's alpine image has a shell already.
  * Without one the line is split into words by the shell's rules for quotes
    and its program is started directly. One static program in a volume,
    `/scripts/scan %f`, is then enough. Pipes, redirections, variables and
    the like are refused when the rule is saved, not passed on as text.
* **Values are variables**: the shell gets the line with
  `${ENOIKO_FLOW_n}` in place of `%n` and the value in the command's
  environment. In a longer quoted text, which may be a line for another
  shell (`sh -c 'scan %f'`), the value is a quoted word, as on Nextcloud.
  A line that hands an unquoted placeholder to `eval` is not supported.
* **Commands do not see the server's environment**, which holds the
  database's address and the signing keys: only `PATH`, `HOME`, `LANG` and
  `TZ`. They start in an empty directory of their own that is deleted after
  them.
* **`%f` is a copy** under the file's own name, made when the command starts.
* **Queued with the change, run at most once.** The engine puts due commands
  into `inplace.nc_flow_runs` (layer schema step 204) in the transaction that
  takes the change off its queue. Up to four run at a time; each leaves the
  queue before it starts, so a crash does not run one twice. A failure is
  logged with the start of what the command wrote to stderr.
* Saving and deleting a rule for everyone is audited (`tag_rule.saved`,
  `tag_rule.deleted`), with the command.

# Differences that stay

* On Nextcloud with local storage `%f` is the stored file itself, and a
  command that writes to it changes it behind Nextcloud's back. Here it
  changes the copy. To store a result, upload it over WebDAV.
* Commands start within seconds, not with the next background job.
* The files in a copied folder count as created. Nextcloud reports nothing
  for them.
* `%x` of a file renamed in a share is its path at the owner, not at the
  recipient. A copy made in the web UI has no `%x`.
* A file deleted while the trash is switched off is no event.
* `%r` (approval app) is not replaced; there is no such app here.

# Rejected

* **A shell in the image**: it would be there for every installation, for a
  feature few use. Being without one is what the image is for.
* **An HTTP call instead of a command**: every existing rule would have to be
  rewritten.
* **On by default**: it would give every administrator account the server's
  own rights.
