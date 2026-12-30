;;; zerostack.el --- Native zerostack client -*- lexical-binding: t; -*-

;; Copyright (C) 2026
;; SPDX-License-Identifier: GPL-3.0-only

;;; Commentary:
;; ERC-style Emacs client for `zerostack --emacs'.  The Rust side sends
;; pre-rendered markdown as line plists; this client only applies faces,
;; clickable artifact links, and optional inline AUCTeX folding.

;;; Code:

(require 'cl-lib)
(require 'button)
(require 'subr-x)
(require 'url-util nil t)
(require 'url-parse)
(require 'project nil t)
(require 'hydra nil t)
(require 'yank-media nil t)

(defgroup zerostack nil
  "Native Emacs client for zerostack."
  :group 'tools)

(defcustom zerostack-command "zerostack"
  "Command used to start a native zerostack Emacs session."
  :type 'string)

(defcustom zerostack-default-cols 100
  "Initial markdown render width sent to zerostack."
  :type 'integer)

(defconst zerostack--default-reasoning-effort-levels
  '("off" "none" "minimal" "low" "medium" "high" "xhigh" "max"))
(defcustom zerostack-default-reasoning-effort nil
  "Reasoning effort for new sessions started from Emacs.
Nil uses zerostack's configuration and model defaults.  An explicit
`--reasoning-effort' argument takes precedence.  This option does not
apply when opening an existing session.  The model must support the level."
  :type `(choice (const :tag "Use zerostack defaults" nil)
                 ,@(mapcar (lambda (level) (list 'const level))
                           zerostack--default-reasoning-effort-levels)))

(defcustom zerostack-buffer-name "*zerostack*"
  "Default zerostack chat buffer name."
  :type 'string)

(defcustom zerostack-board-buffer-name "*zerostack board*"
  "Default zerostack project board buffer name."
  :type 'string)

(defcustom zerostack-board-directories nil
  "Extra directories to show on `zerostack-board'.

These are Emacs-side pins for directories that may not have any saved
zerostack sessions yet.  They are hidden automatically when the Rust board
snapshot already contains the directory as a project, worktree, workspace, or
session cwd."
  :type '(repeat directory))

(defcustom zerostack-board-folds-file nil
  "File used to persist board fold state.
Nil uses `board-folds.json' in the zerostack data directory.  Set it to
`none' to disable persistence."
  :type '(choice (const :tag "Default location" nil)
                 (const :tag "Disable persistence" none)
                 file))

(defcustom zerostack-auctex-preview t
  "When non-nil, render LaTeX spans in place with AUCTeX helpers.

Automatic LaTeX rendering is strictly inline: source artifacts are not displayed
unless explicitly opened with `/latex' or `zerostack-open-artifact-at-point'."
  :type 'boolean)

(defcustom zerostack-auctex-display-buffer nil
  "Obsolete compatibility option; automatic LaTeX rendering stays inline."
  :type 'boolean)

(defcustom zerostack-auctex-fold t
  "When non-nil, use AUCTeX `TeX-fold-mode' for inline LaTeX display.

This gives chat-buffer LaTeX spans lightweight Unicode-style folding for common
math macros while keeping the original LaTeX source and artifact link intact."
  :type 'boolean)

(defcustom zerostack-prompt "zs> "
  "Prompt displayed at the bottom of zerostack chat buffers."
  :type 'string)

(defface zerostack-normal-face
  '((t :inherit default))
  "Normal zerostack output face.")

(defface zerostack-heading-face
  '((t :inherit font-lock-function-name-face :weight bold))
  "Heading zerostack output face.")

(defface zerostack-code-face
  '((t :inherit fixed-pitch :background unspecified))
  "Code zerostack output face.")

(defface zerostack-code-block-face
  '((t :inherit fixed-pitch :background unspecified))
  "Code block zerostack output face.")

(defface zerostack-table-face
  '((t :inherit fixed-pitch))
  "Table zerostack output face.")

(defface zerostack-table-border-face
  '((t :inherit (fixed-pitch shadow)))
  "Table border zerostack output face.")

(defface zerostack-bold-face
  '((t :weight bold))
  "Bold zerostack output face.")

(defface zerostack-italic-face
  '((t :slant italic))
  "Italic zerostack output face.")

(defface zerostack-quote-face
  '((t :inherit font-lock-comment-face))
  "Block quote zerostack output face.")

(defface zerostack-list-marker-face
  '((t :inherit font-lock-keyword-face :weight bold))
  "List marker zerostack output face.")

(defface zerostack-muted-face
  '((t :inherit shadow))
  "Muted zerostack output face.")

(defface zerostack-link-face
  '((t :inherit link))
  "Clickable zerostack artifact face.")

(defface zerostack-user-face
  '((t :inherit font-lock-string-face))
  "User message face.")

(defface zerostack-tool-face
  '((t :inherit font-lock-keyword-face))
  "Tool event face.")

(defface zerostack-reasoning-face
  '((t :inherit font-lock-comment-face :slant italic))
  "Reasoning artifact face.")

(defface zerostack-error-face
  '((t :inherit error))
  "Error face.")

(defface zerostack-warning-face
  '((t :inherit warning))
  "Warning face.")

(defface zerostack-prompt-face
  '((t :inherit minibuffer-prompt :weight bold))
  "Input prompt face.")

(defface zerostack-latex-face
  '((t :inherit default :underline nil))
  "Face used for LaTeX spans with preview metadata.")

(defface zerostack-board-project-face
  '((t :inherit font-lock-function-name-face :weight bold))
  "Face used for zerostack board project rows.")

(defface zerostack-board-worktree-face
  '((t :inherit font-lock-variable-name-face))
  "Face used for zerostack board worktree rows.")

(defface zerostack-board-session-face
  '((t :inherit default))
  "Face used for zerostack board session rows.")

(defface zerostack-board-alive-face
  '((t :inherit success :weight bold))
  "Face used for zerostack board rows with live sessions.")

(defface zerostack-board-thinking-face
  '((t :inherit font-lock-constant-face :weight bold))
  "Face used for zerostack board sessions that are currently thinking.")

(defface zerostack-board-input-face
  '((t :inherit warning :weight bold))
  "Face used for zerostack board sessions waiting for user input.")

(defconst zerostack--face-map
  '((zs-normal . zerostack-normal-face)
    (zs-heading . zerostack-heading-face)
    (zs-code . zerostack-code-face)
    (zs-code-block . zerostack-code-block-face)
    (zs-table . zerostack-table-face)
    (zs-table-border . zerostack-table-border-face)
    (zs-bold . zerostack-bold-face)
    (zs-italic . zerostack-italic-face)
    (zs-quote . zerostack-quote-face)
    (zs-list-marker . zerostack-list-marker-face)
    (zs-muted . zerostack-muted-face)
    (zs-link . zerostack-link-face)
    (zs-user . zerostack-user-face)
    (zs-tool . zerostack-tool-face)
    (zs-reasoning . zerostack-reasoning-face)
    (zs-error . zerostack-error-face)
    (zs-success . success))
  "Mapping from protocol face atoms to Emacs faces.")

(defvar zerostack-mode-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "RET") #'zerostack-send-input)
    (define-key map (kbd "M-p") #'zerostack-history)
    (define-key map (kbd "C-c C-b") #'zerostack-btw)
    (define-key map (kbd "C-c C-q") #'zerostack-queue)
    (define-key map (kbd "TAB") #'completion-at-point)
    (define-key map (kbd "C-y") #'zerostack-yank)
    (define-key map [remap yank] #'zerostack-yank)
    (define-key map (kbd "C-RET") #'zerostack-insert-newline)
    (define-key map (kbd "C-<return>") #'zerostack-insert-newline)
    (define-key map (kbd "M-RET") #'zerostack-insert-newline)
    (define-key map (kbd "M-<return>") #'zerostack-insert-newline)
    (define-key map (kbd "C-c C-c") #'zerostack-abort)
    (define-key map (kbd "C-c C-m") #'zerostack-command-menu)
    (define-key map (kbd "C-c /") #'zerostack-command-menu)
    (define-key map (kbd "C-c i") #'zerostack-html-controls-mode)
    (define-key map (kbd "C-c C-f") #'zerostack-html-toggle-fullscreen)
    (define-key map (kbd "C-c C-a") #'zerostack-attach)
    (define-key map (kbd "C-c C-o") #'zerostack-open-artifact-at-point)
    (define-key map (kbd "C-c C-s") #'zerostack-request-status)
    (define-key map (kbd "C-c C-w") #'zerostack-rewind)
    (define-key map (kbd "C-c C-r") #'zerostack-redo)
    map)
  "Keymap for `zerostack-mode'.")

(defvar zerostack-artifact-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "RET") #'zerostack-open-artifact-at-point)
    (define-key map [mouse-2] #'zerostack-open-artifact-at-point)
    map)
  "Keymap used on clickable artifact and LaTeX spans.")

(defvar zerostack-url-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "RET") #'zerostack-open-url-at-point)
    (define-key map [mouse-2] #'zerostack-open-url-at-point)
    map)
  "Keymap used on Markdown links.")

(defun zerostack-board--bind-keys (map)
  (set-keymap-parent map special-mode-map)
  (define-key map (kbd "TAB") #'zerostack-board-toggle)
  (define-key map (kbd "<backtab>") #'zerostack-board-toggle-all)
  (define-key map (kbd "S-TAB") #'zerostack-board-toggle-all)
  (define-key map (kbd "g") #'zerostack-board-refresh)
  (define-key map (kbd "S") #'zerostack-board-search-sessions)
  (define-key map (kbd "j") #'zerostack-board-jump)
  (define-key map (kbd "o") #'zerostack-board-open)
  (define-key map (kbd "A") #'zerostack-board-open-attention)
  (define-key map (kbd "a") #'zerostack-agent)
  (define-key map (kbd "l") #'zerostack-login)
  (define-key map (kbd "t") #'zerostack-board-track-action)
  (define-key map (kbd "c") #'zerostack-board-create-at-point)
  (define-key map (kbd "d") #'zerostack-board-set-description-at-point)
  (define-key map (kbd "R") #'zerostack-restart-idle-sessions)
  (define-key map (kbd "s") #'zerostack-board-stop-at-point)
  (define-key map (kbd "x") #'zerostack-board-trash-at-point)
  (define-key map (kbd "RET") #'zerostack-board-open-at-point)
  (define-key map [mouse-2] #'zerostack-board-open-at-point)
  map)

(defvar zerostack-board-mode-map
  (zerostack-board--bind-keys (make-sparse-keymap))
  "Keymap for `zerostack-board-mode'.")

(zerostack-board--bind-keys zerostack-board-mode-map)

(defvar zerostack-global-mode-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "C-c z") #'zerostack-board-add-current-directory)
    map)
  "Global keymap for zerostack convenience commands.")

(defvar-local zerostack--host nil "SSH host of this session; nil for local sessions.")
(defvar-local zerostack--remote-log nil)
(defvar-local zerostack--process nil)
(defvar-local zerostack--btw-sides nil)
(defvar-local zerostack--btw-source nil)
(defvar-local zerostack--btw-request nil)
(defvar-local zerostack--server-process nil)
(defvar-local zerostack--server-args nil)
(defvar-local zerostack--startup-timer nil)
(defvar-local zerostack--socket nil)
(defvar-local zerostack--session nil)
(defvar-local zerostack--pid nil)
(defvar-local zerostack--detached-restart nil)
(defvar-local zerostack--session-title nil)
(defvar-local zerostack--cwd nil)
(defvar-local zerostack--worktree-dir nil)
(defvar-local zerostack--provider nil)
(defvar-local zerostack--model nil)
(defvar-local zerostack--subagent-provider nil)
(defvar-local zerostack--subagent-model nil)
(defvar-local zerostack--subagent-models nil)
(defvar-local zerostack--tokens nil)
(defvar-local zerostack--reasoning-tokens nil)
(defvar-local zerostack--context-window nil)
(defvar-local zerostack--protocol nil)
(defvar-local zerostack--cols nil)
(defvar-local zerostack--metadata-status-request nil)
(defvar-local zerostack--line-markers nil)
(defvar-local zerostack--activity-rows nil)
(defvar-local zerostack--pending-activity-rows nil)
(defvar-local zerostack--activity-path nil)
(defvar-local zerostack--activity-offset 0)
(defvar-local zerostack--backfill-queue nil)
(defvar-local zerostack--backfill-timer nil)
(defvar-local zerostack--notice-start-marker nil)
(defvar-local zerostack--prompt-start-marker nil)
(defvar-local zerostack--input-marker nil)
(defvar-local zerostack--controls-start-marker nil)
(defvar-local zerostack--line-buffer "")
(defvar-local zerostack--request-counter 0)
(defvar-local zerostack--thinking nil)
(defvar-local zerostack--loop-active nil)
(defvar-local zerostack--loop-label nil)
(defvar-local zerostack--thinking-level "on")
(defvar-local zerostack--fast-mode-available nil)
(defvar-local zerostack--fast-mode nil)
(defvar-local zerostack--reasoning-effort-supported nil)
(defvar-local zerostack--reasoning-effort nil)
(defvar-local zerostack--reasoning-efforts nil)
(defvar-local zerostack--status nil)
(defvar-local zerostack--memory-activity nil
  "Hindsight operations in flight, as (LABEL . START) pairs.")
(defvar-local zerostack--memory-timer nil
  "Timer refreshing elapsed Hindsight time in the status line.")
(defvar-local zerostack--notice nil)
(defvar-local zerostack--notice-timer nil)
(defvar-local zerostack--ready-notify-timer nil)
(defvar-local zerostack--send-function nil)
(defvar-local zerostack--pending-permissions nil)
(defvar-local zerostack--artifacts nil)
(defvar-local zerostack--clipboard-temp-files nil)
(defvar-local zerostack--latex-items nil)
(defvar-local zerostack--latex-overlays nil)
(defvar-local zerostack--last-notice nil)

(defcustom zerostack-notify-on-ready t
  "When non-nil, send notify-send when a session needs input."
  :type 'boolean)

(defvar zerostack-notify-function #'zerostack--send-notification
  "Function that sends one desktop notification.
It receives the notification summary and body as two strings.  Tests
bind this to a recording function instead of running `notify-send'.")

(defcustom zerostack-notice-timeout 2.0
  "Seconds before transient zerostack prompt notices are cleared."
  :type 'number)

(cl-defstruct zerostack-machine host snapshot process error)
(defvar-local zerostack-board--machines nil)
(defvar-local zerostack-board--folds nil)
(defvar-local zerostack-board--depth nil)
(defvar zerostack-board--forced-fold nil)
(defvar-local zerostack-board--session-cache nil
  "Cache of sessions and subagent children for the current snapshot.")
(defvar-local zerostack-board--chat-buffer-cache nil
  "Render-local index of open chat buffers by session and socket.")
(defvar-local zerostack-board--snapshot nil)
(defvar-local zerostack-board--show-completed nil)
(defvar-local zerostack-board--fetch-function nil)
(defvar-local zerostack-board--session-limits nil)
(defvar-local zerostack-session-search--process nil)
(defvar-local zerostack-session-search--query nil)
(defvar zerostack--loaded-file (or load-file-name buffer-file-name)
  "File this Emacs loaded zerostack from, so version skew can name it.")

(defvar zerostack--config-command-function nil
  "Optional test hook used instead of invoking `zerostack-command config'.")

(defmacro zerostack--without-undo (&rest body)
  "Run BODY without recording buffer undo entries."
  (declare (indent 0) (debug t))
  `(let ((buffer-undo-list t))
     ,@body))

(defun zerostack--unwrap-copy (text)
  "Remove display-only newlines from copied TEXT, keeping span properties."
  (let ((start 0) (end (length text)) wrap parts)
    (while (setq wrap (text-property-any start end 'zerostack-soft-wrap t text))
      (push (substring text start wrap) parts)
      (setq start (1+ wrap)))
    (if parts
        (apply #'concat (nreverse (cons (substring text start) parts)))
      text)))

(defun zerostack--install-copy-filter ()
  (add-function :filter-return (local 'filter-buffer-substring-function)
                #'zerostack--unwrap-copy))

(defun zerostack--refresh-copy-filters ()
  "Update open transcripts without resetting their display state."
  (dolist (buffer (buffer-list))
    (with-current-buffer buffer
      (when (derived-mode-p 'zerostack-mode 'zerostack-archive-mode)
        (zerostack--install-copy-filter)))))

;; Reloading the client and restarting the daemon both reuse existing buffers.
(zerostack--refresh-copy-filters)

(defun zerostack--setup-transcript-display ()
  "Set up display state shared by live transcripts and read-only archives."
  (zerostack--install-copy-filter)
  (setq-local zerostack--latex-items (make-hash-table :test 'equal))
  (setq-local zerostack--artifacts nil)
  (setq-local zerostack--latex-overlays nil)
  (setq truncate-lines nil))

(defun zerostack--prefix (host)
  "Return the TRAMP prefix for SSH host HOST (an alias or user@host)."
  (when host (concat "/ssh:" host ":")))

(defun zerostack--directory-host ()
  "Return the SSH host of `default-directory', or nil for local files.
Keep the username from /ssh:user@host: so it matches the board's host entry."
  (when-let* ((prefix (file-remote-p default-directory)))
    (let* ((user (file-remote-p default-directory 'user))
           (host (file-remote-p default-directory 'host))
           (host (if user (concat user "@" host) host)))
      (unless (equal prefix (zerostack--prefix host))
        (user-error "Use /ssh:HOST: with a host configured in the Zerostack board"))
      host)))

(defun zerostack--host-path (host path)
  "Map a native absolute PATH to HOST without making a network request."
  (if (not host) path
    (unless (and (stringp path) (string-prefix-p "/" path)
                 (not (string-match-p "\0" path)))
      (user-error "Invalid path from %s: %s" host path))
    (concat (zerostack--prefix host) path)))

(defun zerostack--native-path (host path)
  "Require a file on HOST and return its native file name."
  (unless (equal (file-remote-p path) (zerostack--prefix host))
    (user-error "Select a file on %s" (or host "the local machine")))
  ;; The directory picker can return /ssh:host:~/...; only TRAMP knows
  ;; the remote home. Resolve it here, never in the board renderer.
  (file-local-name (expand-file-name path)))

(defun zerostack--diagnostic (output stderr)
  "Return what a failed zerostack command said.
OUTPUT is the buffer that received stdout and STDERR the buffer that
received diagnostics. Warnings there (a stale config key, say) must not
be read as part of the S-expression reply, so an error reports STDERR
when it has text and falls back to OUTPUT."
  (let ((text (and (buffer-live-p stderr)
                   (with-current-buffer stderr (string-trim (buffer-string))))))
    (if (and text (not (string-empty-p text)))
        text
      (string-trim (with-current-buffer output (buffer-string))))))

(defun zerostack--file-text (path)
  "Return the trimmed contents of PATH, or an empty string."
  (with-temp-buffer
    (insert-file-contents path)
    (string-trim (buffer-string))))

(defun zerostack--remote-command (host args &optional cwd)
  "Run ARGS on HOST in native directory CWD through the local executable."
  (append (list zerostack-command "emacs-remote" host)
          (when cwd (list "--cwd" cwd)) '("--") args))

(defun zerostack--remote-request (host args callback &optional cwd input)
  "Run a one-shot command asynchronously.  Call CALLBACK with stdout and error.
Use the local executable when HOST is nil.  Keep SSH diagnostics separate.
Optional INPUT goes to stdin, never into command arguments."
  (let ((owner (current-buffer))
        (default-directory (expand-file-name "~" "/"))
        (out (generate-new-buffer " *zerostack remote output*"))
        (err (generate-new-buffer " *zerostack remote diagnostics*"))
        timer)
    (condition-case error-data
        (let ((proc (make-process
                     :name (format "zerostack-%s" host) :buffer out :stderr err
                     :command (if host (zerostack--remote-command host args cwd)
                                (cons zerostack-command args))
                     :connection-type 'pipe :coding 'utf-8-unix :noquery t
                     :sentinel
                     (lambda (process event)
                       (when (memq (process-status process) '(exit signal failed))
                         (when timer (cancel-timer timer))
                         (unwind-protect
                             (when (buffer-live-p owner)
                               (with-current-buffer owner
                                 (funcall callback
                                          (with-current-buffer out (buffer-string))
                                          (unless (zerop (process-exit-status process))
                                            (format "%s: %s %s" host (string-trim event)
                                                    (with-current-buffer err
                                                      (string-trim (buffer-string))))))))
                           (kill-buffer out) (kill-buffer err)))))))
          (when input
            (process-send-string proc input)
            (process-send-eof proc))
          (setq timer (run-at-time 120 nil (lambda ()
                                             (when (process-live-p proc)
                                               (delete-process proc)))))
          proc)
      (error (kill-buffer out) (kill-buffer err)
             (signal (car error-data) (cdr error-data))))))

;;;###autoload
(define-derived-mode zerostack-mode fundamental-mode "zerostack"
  "Major mode for native zerostack sessions."
  (setq-local zerostack--host (zerostack--directory-host))
  (add-hook 'completion-at-point-functions #'zerostack--file-completion nil t)
  (add-hook 'kill-buffer-hook #'zerostack--btw-disconnected nil t)
  (add-hook 'change-major-mode-hook #'zerostack--btw-disconnected nil t)
  (setq-local zerostack--cols zerostack-default-cols)
  (setq-local zerostack--session-title nil)
  (setq-local zerostack--cwd (zerostack--native-path zerostack--host default-directory))
  (setq-local zerostack--worktree-dir zerostack--cwd)
  (setq-local zerostack--provider nil)
  (setq-local zerostack--model nil)
  (setq-local zerostack--subagent-provider nil)
   (setq-local zerostack--subagent-model nil)
   (setq-local zerostack--subagent-models nil)
  (setq-local zerostack--tokens nil)
  (setq-local zerostack--reasoning-tokens nil)
  (setq-local zerostack--context-window nil)
  (setq-local zerostack--metadata-status-request nil)
  (setq-local zerostack--line-markers nil)
  (setq-local zerostack--backfill-queue nil)
  (setq-local zerostack--backfill-timer nil)
  (setq-local zerostack--notice-start-marker nil)
  (setq-local zerostack--controls-start-marker nil)
  (setq-local zerostack--line-buffer "")
  (setq-local zerostack--request-counter 0)
  (setq-local zerostack--thinking nil)
  (setq-local zerostack--loop-active nil)
  (setq-local zerostack--loop-label nil)
  (setq-local zerostack--thinking-level "on")
  (setq-local zerostack--fast-mode-available nil)
  (setq-local zerostack--fast-mode nil)
  (setq-local zerostack--reasoning-effort-supported nil)
  (setq-local zerostack--reasoning-effort nil)
  (setq-local zerostack--reasoning-efforts nil)
  (setq-local zerostack--status nil)
  (setq-local zerostack--memory-activity nil)
  (setq-local zerostack--memory-timer nil)
   (setq-local zerostack--notice nil)
   (setq-local zerostack--notice-timer nil)
   (setq-local zerostack--ready-notify-timer nil)
   (setq-local zerostack--pending-permissions (make-hash-table :test 'eql))
  (zerostack--setup-transcript-display)
  (setq-local zerostack--clipboard-temp-files nil)
  (setq-local zerostack--last-notice nil)
  (setq truncate-lines nil)
  (when (fboundp 'yank-media-handler)
    (yank-media-handler "\\`image/" #'zerostack--yank-media-image))
  (zerostack--ensure-prompt))

(defun zerostack--chat-buffer-name (&optional title dir)
  "Return a chat buffer name for session TITLE in worktree DIR."
  (format "*zerostack: %s @ %s*"
          (zerostack--buffer-component (or title "session"))
          (zerostack--buffer-component
           (if (and dir (not (string-empty-p dir)))
               (file-name-nondirectory (directory-file-name dir))
             "worktree"))))

(defun zerostack--buffer-component (value)
  "Return VALUE normalized for use inside a buffer name."
  (let ((text (zerostack--status-text (format "%s" (or value "")))))
    (if (string-empty-p text) "-" text)))

(defun zerostack--set-session-metadata (&optional title cwd worktree-dir)
  "Store session TITLE, CWD, and WORKTREE-DIR and rename the buffer."
  (when (and title (not (string-empty-p title)))
    (setq zerostack--session-title title))
  (when (and cwd (not (string-empty-p cwd)))
    (setq zerostack--cwd (file-name-as-directory cwd)))
  (when (and worktree-dir (not (string-empty-p worktree-dir)))
    (setq zerostack--worktree-dir (file-name-as-directory worktree-dir)))
  (when-let ((dir (or zerostack--worktree-dir zerostack--cwd)))
    (if zerostack--host
        (setq default-directory (zerostack--host-path zerostack--host (or zerostack--cwd dir)))
      (when (file-directory-p dir)
        (setq default-directory (file-name-as-directory dir)))))
  (zerostack--rename-chat-buffer))

(defun zerostack--rename-chat-buffer ()
  "Rename the current chat buffer from known session metadata."
  (let ((title (or zerostack--session-title
                   (and zerostack--session
                        (if (> (length zerostack--session) 8)
                            (substring zerostack--session 0 8)
                          zerostack--session))
                   "session"))
        (dir (or zerostack--worktree-dir zerostack--cwd default-directory)))
    (rename-buffer (zerostack--chat-buffer-name
                    (if zerostack--host (format "[%s] %s" zerostack--host title) title) dir) t)))

(defun zerostack--normalize-socket (socket)
  "Return SOCKET normalized for buffer matching."
  (when (and socket (not (string-empty-p socket)))
    (if (string-prefix-p "/" socket) socket (expand-file-name socket))))

(defun zerostack--session-id-from-args (args)
  "Return a `--session' value from ARGS, when present."
  (cl-loop for rest on args
           for arg = (car rest)
           when (and (stringp arg) (string= arg "--session"))
           return (cadr rest)
           when (and (stringp arg) (string-prefix-p "--session=" arg))
           return (substring arg (length "--session="))))

(defun zerostack--chat-buffer-p (buffer)
  "Return non-nil when BUFFER is a zerostack chat buffer."
  (and (buffer-live-p buffer)
       (with-current-buffer buffer
         (derived-mode-p 'zerostack-mode))))

(defun zerostack--find-chat-buffer (&optional session socket exclude host)
  "Find a chat buffer for SESSION or SOCKET, excluding EXCLUDE."
  (let ((socket (zerostack--normalize-socket socket))
        (machine (or host zerostack--host)))
    (cl-find-if
     (lambda (buffer)
       (and (not (eq buffer exclude))
            (zerostack--chat-buffer-p buffer)
            (equal machine (buffer-local-value 'zerostack--host buffer))
            (with-current-buffer buffer
              (or (and session zerostack--session
                       (equal session zerostack--session))
                  (and socket zerostack--socket
                       (equal socket (zerostack--normalize-socket zerostack--socket)))))))
     (buffer-list))))

(defun zerostack--connected-to-socket-p (socket)
  "Return non-nil if current buffer has a live process connected to SOCKET."
  (and (process-live-p zerostack--process)
       (equal (zerostack--normalize-socket socket)
              (zerostack--normalize-socket zerostack--socket))))

(defun zerostack--startup-active-p ()
  "Return non-nil when current buffer is still starting a worker."
  (or zerostack--startup-timer
      (process-live-p zerostack--server-process)))

(defun zerostack--delete-current-processes ()
  "Delete processes and timers owned by the current zerostack buffer."
  (zerostack--btw-disconnected)
  (when zerostack--startup-timer
    (cancel-timer zerostack--startup-timer)
    (setq zerostack--startup-timer nil))
  (when zerostack--notice-timer
    (cancel-timer zerostack--notice-timer)
    (setq zerostack--notice-timer nil))
  (when (process-live-p zerostack--process)
    (delete-process zerostack--process))
  (setq zerostack--process nil)
  (when (process-live-p zerostack--server-process)
    (delete-process zerostack--server-process))
  (setq zerostack--server-process nil))

(defun zerostack--dedupe-current-chat-buffer ()
  "Ensure current session/socket is represented by only one live chat buffer.

When another live buffer already owns this session, schedule this duplicate buffer
for removal and show the existing buffer.  When the duplicate is stale, remove the
stale buffer and keep the current connection."
  (when-let ((duplicate (zerostack--find-chat-buffer zerostack--session
                                                     zerostack--socket
                                                     (current-buffer))))
    (if (with-current-buffer duplicate (process-live-p zerostack--process))
        (let ((current (current-buffer)))
          (zerostack--delete-current-processes)
          (run-at-time
           0 nil
           (lambda (buffer existing)
             (when (buffer-live-p buffer)
               (kill-buffer buffer))
             (when (buffer-live-p existing)
               (pop-to-buffer existing)))
           current duplicate)
          t)
      (kill-buffer duplicate)
      nil)))

(defun zerostack--new-session-args (args)
  "Add the default reasoning effort to ARGS for a fresh session."
  (if (or (not zerostack-default-reasoning-effort)
          (cl-loop for arg in args
                   until (equal arg "--")
                   thereis (or (member arg '("--session" "--continue" "-c"
                                             "--resume" "-r" "--reasoning-effort"))
                               (string-prefix-p "--session=" arg)
                               (string-prefix-p "--reasoning-effort=" arg))))
      args
    (cons "--reasoning-effort" (cons zerostack-default-reasoning-effort args))))
;;;###autoload
(defun zerostack (&optional args title cwd worktree-dir session-id)
  "Start `zerostack --emacs' and connect to its native socket.

With prefix argument, read extra command-line ARGS."
  (interactive
   (list (when current-prefix-arg
           (split-string-shell-command (read-shell-command "zerostack args: ")))))
  (let* ((args (or args nil))
         (session-id (or session-id (zerostack--session-id-from-args args)))
         (existing (and session-id (zerostack--find-chat-buffer session-id nil nil
                                                                (zerostack--directory-host)))))
    (if existing
        (progn
          (with-current-buffer existing
            (setq zerostack--session session-id)
            (zerostack--set-session-metadata title cwd worktree-dir)
            (unless (or (process-live-p zerostack--process)
                        (zerostack--startup-active-p))
              (zerostack--append-local-line "starting zerostack --emacs" 'zs-muted)
              (zerostack--start-server args)))
          (pop-to-buffer existing)
          existing)
      (let ((buffer (generate-new-buffer
                     (zerostack--chat-buffer-name title (or worktree-dir cwd default-directory)))))
        (with-current-buffer buffer
          (zerostack-mode)
          (setq zerostack--session session-id)
          (zerostack--set-session-metadata title cwd worktree-dir)
          (zerostack--append-local-line "starting zerostack --emacs" 'zs-muted)
          (zerostack--start-server (if session-id args (zerostack--new-session-args args))))
        (pop-to-buffer buffer)
        buffer))))

;;;###autoload
(defun zerostack-connect (socket &optional title cwd worktree-dir session-id)
  "Connect to an existing native zerostack SOCKET."
  (interactive "fzerostack socket: ")
  (let* ((socket (zerostack--normalize-socket socket))
         (existing (zerostack--find-chat-buffer session-id socket nil (zerostack--directory-host))))
    (if existing
        (progn
          (with-current-buffer existing
            (when session-id
              (setq zerostack--session session-id))
            (zerostack--set-session-metadata title cwd worktree-dir)
            (unless (zerostack--connected-to-socket-p socket)
              (zerostack--delete-current-processes)
              (zerostack--connect-buffer socket)))
          (pop-to-buffer existing)
          existing)
      (let ((buffer (generate-new-buffer
                     (zerostack--chat-buffer-name title (or worktree-dir cwd default-directory)))))
        (with-current-buffer buffer
          (zerostack-mode)
          (setq zerostack--session session-id)
          (zerostack--set-session-metadata title cwd worktree-dir)
          (zerostack--connect-buffer socket))
        (pop-to-buffer buffer)
        buffer))))

;;;###autoload
(defun zerostack-list-sessions ()
  "Show live native Emacs zerostack sessions using `zerostack --emacs-list'."
  (interactive)
  (let ((buffer (get-buffer-create "*zerostack sessions*")))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer)
        (let ((status (call-process zerostack-command nil buffer nil "--emacs-list")))
          (unless (zerop status)
            (goto-char (point-max))
            (insert (format "\nzerostack --emacs-list exited with %s\n" status))))
        (special-mode)))
    (pop-to-buffer buffer)))

;;;###autoload
(defun zerostack-board ()
  "Show the zerostack project/worktree/session board."
  (interactive)
  (let ((buffer (get-buffer-create zerostack-board-buffer-name)))
    (with-current-buffer buffer
      (unless (derived-mode-p 'zerostack-board-mode)
        (zerostack-board-mode))
      (zerostack-board-refresh))
    (pop-to-buffer buffer)))

;;;###autoload
(defun zerostack-board-add-current-directory ()
  "Add the current project or directory to `zerostack-board' and show it.

The root is resolved with Projectile when available, then `project.el', then
`default-directory'.  Existing board entries are not duplicated.  From a
remote session, show the local board without pinning the remote directory."
  (interactive)
  (let* ((remote (file-remote-p default-directory))
         (dir (unless remote (zerostack-board--current-directory-root)))
         (snapshot
          (let ((default-directory
                 (if remote (expand-file-name "~" "/") default-directory)))
            (ignore-errors (zerostack-board--fetch))))
         (already (and dir snapshot
                       (zerostack-board--snapshot-has-directory-p snapshot dir)))
         (added (and dir (not already)
                     (zerostack-board--remember-directory dir)))
         (buffer (get-buffer-create zerostack-board-buffer-name)))
    (cond
     (remote
      (message "Showing zerostack board; remote directories are not pinned locally"))
     (already (message "zerostack board already contains %s" dir))
     (added (message "Added %s to zerostack board" dir))
     (t (message "zerostack board already has %s pinned" dir)))
    (with-current-buffer buffer
      (unless (derived-mode-p 'zerostack-board-mode)
        (zerostack-board-mode))
      (when (file-remote-p default-directory)
        (setq-local default-directory (expand-file-name "~" "/")))
      (if snapshot
          (zerostack-board--apply-snapshot snapshot)
        (zerostack-board-refresh)))
    (pop-to-buffer buffer)))

;;;###autoload
(define-minor-mode zerostack-global-mode
  "Global zerostack keybindings."
  :global t
  :keymap zerostack-global-mode-map)

(zerostack-global-mode 1)

;;;###autoload
(define-derived-mode zerostack-board-mode special-mode "zerostack-board"
  "Major mode for the zerostack project/worktree/session board."
  (setq truncate-lines t)
  (when (file-remote-p default-directory)
    (setq-local default-directory (expand-file-name "~" "/")))
  (setq-local zerostack-board--session-limits (make-hash-table :test 'equal))
  (zerostack-board--load-folds)
  (setq-local revert-buffer-function #'zerostack-board--revert))

(defun zerostack-board--revert (_ignore-auto _noconfirm)
  "Refresh a zerostack board buffer for `revert-buffer'."
  (zerostack-board-refresh))

(defvar-local zerostack-board--refresh-process nil)


(defun zerostack-board--row-id (item)
  (when item
    (mapcar (lambda (k) (plist-get item k)) '(:host :type :id :attention :path :key))))

(defun zerostack-board--redraw ()
  "Keep point on the same host and row as asynchronous results arrive."
  (let ((key (zerostack-board--row-id (zerostack-board--item-at-point)))
        (line (line-number-at-pos)) (column (current-column)))
    (zerostack-board--render zerostack-board--snapshot)
    (goto-char (point-min))
    (when key
      (while (and (not (eobp))
                  (not (equal key (zerostack-board--row-id (zerostack-board--item-at-point)))))
        (goto-char (next-single-property-change (point) 'zerostack-board-item nil (point-max)))))
    (if (or (not key) (eobp))
        (zerostack--goto-line-column line column)
      (move-to-column column))))

(defun zerostack-board--folds-file ()
  "Return the file used to persist board folds, or nil when disabled."
  (cond
   ((eq zerostack-board-folds-file 'none) nil)
   ((null zerostack-board-folds-file)
    (expand-file-name "board-folds.json" (zerostack-board--data-dir)))
   (t (expand-file-name zerostack-board-folds-file))))

(defun zerostack-board--load-folds ()
  "Load persisted board fold state for the current buffer."
  (setq-local zerostack-board--folds (make-hash-table :test 'equal))
  (setq-local zerostack-board--depth nil)
  (let ((file (zerostack-board--folds-file)))
    (when (and file (file-readable-p file))
      (condition-case nil
          (let* ((json (with-temp-buffer
                         (insert-file-contents file)
                         (json-parse-string (buffer-string)
                                            :object-type 'hash-table
                                            :null-object nil :false-object nil)))
                 (depth (gethash "depth" json))
                 (folds (gethash "folds" json)))
            (when (and (integerp depth) (<= 1 depth 3))
              (setq-local zerostack-board--depth depth))
            (when (hash-table-p folds)
              (maphash
               (lambda (key value)
                 (when (member value '("folded" "children" "subtree"))
                   (puthash key (intern value) zerostack-board--folds)))
               folds)))
        (error nil)))))

(defun zerostack-board--save-folds ()
  "Persist the current board folds and depth."
  (let ((file (zerostack-board--folds-file)))
    (when file
      (let ((dir (file-name-directory file)))
        (when dir (make-directory dir t)))
      (let ((folds (make-hash-table :test 'equal)))
        (when (hash-table-p zerostack-board--folds)
          (maphash (lambda (key value)
                     (puthash key (symbol-name value) folds))
                   zerostack-board--folds))
        (condition-case nil
            (write-region
             (json-serialize
              (if zerostack-board--depth
                  (list :depth zerostack-board--depth :folds folds)
                (list :folds folds)))
             nil file nil 'silent)
          (error nil))))))

(defun zerostack-board--ensure-folds ()
  (unless (hash-table-p zerostack-board--folds)
    (setq-local zerostack-board--folds (make-hash-table :test 'equal)))
  zerostack-board--folds)

(defun zerostack-board--fold-key (type host &optional identity)
  "Return the fold key for TYPE on HOST with optional IDENTITY."
  (format "%s|%s|%s" (or host "local") type (or identity "")))

(defun zerostack-board--machine-fold-key (host)
  (zerostack-board--fold-key "machine" host))

(defun zerostack-board--fold-state (key)
  (and (hash-table-p zerostack-board--folds)
       (gethash key zerostack-board--folds)))

(defun zerostack-board--set-fold (key state)
  "Set KEY's explicit fold state to STATE, or clear it when nil."
  (let ((folds (zerostack-board--ensure-folds)))
    (if state (puthash key state folds) (remhash key folds)))
  (zerostack-board--save-folds))

(defun zerostack-board--depth-fold (kind depth)
  (pcase kind
    ('machine (if (>= depth 1) 'open 'folded))
    ('project (if (>= depth 2) 'open 'folded))
    ('worktree (if (>= depth 3) 'open 'folded))
    ('workspace (if (>= depth 3) 'open 'folded))
    ('subagents (if (>= depth 3) 'open 'folded))
    (_ 'open)))

(defun zerostack-board--effective-fold (key kind &optional auto)
  "Return the effective fold mode for KEY of KIND.
AUTO means the legacy auto-collapse behavior applies when nothing else does.
An explicit node state takes precedence over an ancestor's forced state."
  (cond
   ((zerostack-board--fold-state key))
   ((eq zerostack-board--forced-fold 'folded) 'folded)
   ((eq zerostack-board--forced-fold 'subtree) 'subtree)
   ((integerp zerostack-board--depth)
    (zerostack-board--depth-fold kind zerostack-board--depth))
   (auto 'auto)
   (t 'open)))

(defun zerostack-board--fold-glyph (mode)
  (pcase mode
    ((or 'folded 'auto) "▸")
    ((or 'open 'children 'subtree) "▾")
    (_ " ")))

(defun zerostack-board--children-forced (mode)
  (pcase mode
    ('children 'folded)
    ('subtree 'subtree)
    (_ nil)))

(defun zerostack-board--summarize-sessions (sessions &optional noun)
  "Return a compact summary of SESSIONS."
  (let ((noun (or noun "session"))
        (total 0) (live 0) (waiting 0) (running 0))
    (dolist (session sessions)
      (setq total (1+ total))
      (when (plist-get session :alive)
        (setq live (1+ live))
        (pcase (plist-get session :activity)
          ((or "waiting-permission" "waiting-input")
           (setq waiting (1+ waiting)))
          ("running" (setq running (1+ running))))))
    (concat (format "%d %s%s" total noun (if (= total 1) "" "s"))
            (if (> live 0) (format " · %d live" live) "")
            (if (> waiting 0) (format " · %d waiting" waiting) "")
            (if (> running 0) (format " · %d running" running) ""))))

(defun zerostack-board--sessions-of-groups (groups)
  "Return all sessions in GROUPS."
  (apply #'append
         (mapcar (lambda (group) (plist-get group :sessions)) groups)))

(defun zerostack-board--sessions-of-projects (projects)
  "Return all sessions in PROJECTS."
  (apply #'append
         (mapcar (lambda (project)
                   (zerostack-board--sessions-of-groups
                    (plist-get project :worktrees)))
                 projects)))

(defun zerostack-board--subagent-mode (session)
  (let* ((id (plist-get session :id))
         (fold-key (zerostack-board--fold-key "subagents" zerostack--host id))
         (limit-key (format "subagents:%s" id))
         (auto (not (zerostack-board--session-limit-set-p limit-key))))
    (zerostack-board--effective-fold fold-key 'subagents auto)))

(defun zerostack-board--machine (host)
  (cl-find host zerostack-board--machines :key #'zerostack-machine-host :test #'equal))

(defun zerostack-board--refresh-machine (machine)
  "Keep the last snapshot usable while fetching MACHINE independently."
  (unless (zerostack-machine-process machine)
    (setf (zerostack-machine-error machine) nil)
    (condition-case problem
        (setf (zerostack-machine-process machine)
              (zerostack--remote-request
               (zerostack-machine-host machine) '("--emacs-board")
               (lambda (output err)
                 (setf (zerostack-machine-process machine) nil)
                 (when (memq machine zerostack-board--machines)
                   (condition-case failure
                       (progn
                         (when err (error "%s" err))
                         (let ((snapshot (car (read-from-string output))))
                           (unless (eq (car-safe snapshot) 'zerostack-board)
                             (error "Invalid remote board snapshot"))
                           (setf (zerostack-machine-snapshot machine) snapshot)))
                     (error (setf (zerostack-machine-error machine)
                                  (error-message-string failure))))
                   (zerostack-board--redraw)))))
      (error (setf (zerostack-machine-error machine) (error-message-string problem))))))

(defun zerostack-board--apply-snapshot (snapshot)
  "Only the local SNAPSHOT selects SSH hosts, never a remote reply."
  (unless (eq (car-safe snapshot) 'zerostack-board)
    (error "Invalid zerostack board snapshot"))
  (setq zerostack-board--snapshot snapshot
        zerostack-board--machines
        (mapcar (lambda (host)
                  (or (zerostack-board--machine host) (make-zerostack-machine :host host)))
                (delete-dups (copy-sequence (plist-get (cdr snapshot) :ssh-hosts)))))
  (mapc #'zerostack-board--refresh-machine zerostack-board--machines)
  (zerostack-board--redraw))

(defun zerostack-board-refresh ()
  "Refresh the zerostack board snapshot asynchronously."
  (interactive)
  (cond
   (zerostack-board--fetch-function
    (zerostack-board--apply-snapshot (zerostack-board--fetch)))
   (zerostack-board--refresh-process nil)
   (t
    (let ((board (current-buffer))
          (output (generate-new-buffer " *zerostack-board-output*"))
          (stderr (generate-new-buffer " *zerostack-board-stderr*")))
      (condition-case err
          (setq zerostack-board--refresh-process
                (make-process
                 :name "zerostack-board" :buffer output :stderr stderr :noquery t
                 :connection-type 'pipe :coding 'utf-8-unix
                 :command (list zerostack-command "--emacs-board")
                 :sentinel (lambda (process _event)
                             (zerostack-board--refresh-finished process board stderr))))
        (error
         (kill-buffer output)
         (kill-buffer stderr)
         (signal (car err) (cdr err))))))))

(defun zerostack-board--refresh-finished (process board &optional stderr)
  "Apply the completed PROCESS snapshot to BOARD and release its buffers.
STDERR holds the command's diagnostics, which never belong in the
snapshot: zerostack warns on stderr about stale config keys, and the
reply is read as an S-expression."
  (when (memq (process-status process) '(exit signal))
    (unwind-protect
        (when (buffer-live-p board)
          (with-current-buffer board
            (when (eq process zerostack-board--refresh-process)
              (setq zerostack-board--refresh-process nil)
              (condition-case err
                  (let ((snapshot
                         (with-current-buffer (process-buffer process)
                           (unless (zerop (process-exit-status process))
                             (error "zerostack --emacs-board exited with %s: %s"
                                    (process-exit-status process)
                                    (zerostack--diagnostic
                                     (process-buffer process) stderr)))
                           (goto-char (point-min))
                           (read (current-buffer)))))
                    (zerostack-board--apply-snapshot snapshot))
                (error (message "zerostack board refresh failed: %s"
                                (error-message-string err)))))))
      (when (buffer-live-p (process-buffer process))
        (kill-buffer (process-buffer process)))
      (when (buffer-live-p stderr)
        (kill-buffer stderr)))))

(defun zerostack-board--refresh-if-visible ()
  "Refresh the board buffer when it already exists."
  (when-let ((buffer (get-buffer zerostack-board-buffer-name)))
    (run-at-time
     0 nil
     (lambda ()
       (when (buffer-live-p buffer)
         (with-current-buffer buffer
           (zerostack-board-refresh)))))))

(defun zerostack-board--fetch ()
  "Fetch and read one board snapshot S-expression."
  (if zerostack-board--fetch-function
      (funcall zerostack-board--fetch-function)
    (let ((stderr (make-temp-file "zerostack-board-stderr-")))
      (unwind-protect
          (with-temp-buffer
            (let ((status (call-process zerostack-command nil (list t stderr)
                                        nil "--emacs-board")))
              (unless (zerop status)
                (error "zerostack --emacs-board exited with %s: %s"
                       status
                       (zerostack--file-text stderr)))
              (goto-char (point-min))
              (read (current-buffer))))
        (delete-file stderr)))))

(define-derived-mode zerostack-session-search-mode special-mode "zerostack-session-search"
  "Major mode for semantic zerostack session search results."
  (setq truncate-lines nil))

(defun zerostack-board-search-sessions ()
  "Search saved zerostack conversations semantically."
  (interactive)
  (let* ((host (get-text-property (point) 'zerostack-machine))
         (query (string-trim (read-string (if host (format "Search sessions on %s: " host)
                                            "Semantic session search: ")))))
    (unless (string-empty-p query)
      (zerostack-session-search query host))))

(defun zerostack-session-search (query &optional host)
  "Show asynchronous semantic saved-session results for QUERY on HOST."
  (let ((buffer (get-buffer-create (format "*zerostack session search: %s%s*"
                                          (if host (format "[%s] " host) "") query))))
    (with-current-buffer buffer
      (unless (derived-mode-p 'zerostack-session-search-mode)
        (zerostack-session-search-mode))
      (when (process-live-p zerostack-session-search--process)
        (delete-process zerostack-session-search--process))
      (setq-local zerostack--host host)
      (setq-local zerostack-session-search--query query)
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert (format "Searching saved conversations for %S...\n" query))
        (goto-char (point-min)))
      (if host
          (setq zerostack-session-search--process
                (zerostack--remote-request
                 host (list "--emacs-board-search" query)
                 (lambda (output err)
                   (setq zerostack-session-search--process nil)
                   (if err
                       (let ((inhibit-read-only t)) (erase-buffer) (insert err))
                     (zerostack-session-search--render (car (read-from-string output)))))))
        (zerostack-session-search--local query buffer)))
    (pop-to-buffer buffer)))

(defun zerostack-session-search--local (query buffer)
  (let ((output (generate-new-buffer " *zerostack-session-search-output*"))
        (stderr (generate-new-buffer " *zerostack-session-search-stderr*")))
    (condition-case err
        (setq-local zerostack-session-search--process
                    (make-process
                     :name "zerostack-session-search" :buffer output :stderr stderr
                     :noquery t
                     :connection-type 'pipe :coding 'utf-8-unix
                     :command (list zerostack-command "--emacs-board-search" query)
                     :sentinel
                     (lambda (process _event)
                       (zerostack-session-search--finished process buffer stderr))))
      (error
       (kill-buffer output)
       (kill-buffer stderr)
       (signal (car err) (cdr err))))))

(defun zerostack-session-search--finished (process buffer &optional stderr)
  "Render PROCESS output into semantic search result BUFFER.
STDERR holds diagnostics, which are kept out of the parsed reply."
  (when (memq (process-status process) '(exit signal))
    (unwind-protect
        (when (buffer-live-p buffer)
          (with-current-buffer buffer
            (when (eq process zerostack-session-search--process)
              (setq zerostack-session-search--process nil)
              (condition-case err
                  (let ((snapshot
                         (with-current-buffer (process-buffer process)
                           (unless (zerop (process-exit-status process))
                             (error "zerostack --emacs-board-search exited with %s: %s"
                                    (process-exit-status process)
                                    (zerostack--diagnostic
                                     (process-buffer process) stderr)))
                           (goto-char (point-min))
                           (read (current-buffer)))))
                    (zerostack-session-search--render snapshot))
                (error
                 (let ((inhibit-read-only t))
                   (erase-buffer)
                   (insert (format "Semantic session search failed: %s\n"
                                   (error-message-string err)))))))))
      (when (buffer-live-p (process-buffer process))
        (kill-buffer (process-buffer process)))
      (when (buffer-live-p stderr)
        (kill-buffer stderr)))))

(defun zerostack-session-search--render (snapshot)
  "Render semantic session-search SNAPSHOT."
  (unless (eq (car-safe snapshot) 'zerostack-session-search)
    (error "Invalid zerostack session search snapshot"))
  (let ((query (plist-get (cdr snapshot) :query))
        (results (plist-get (cdr snapshot) :results))
        (inhibit-read-only t))
    (erase-buffer)
    (insert (propertize (format "semantic session search: %s\n" query)
                        'face 'zerostack-heading-face))
    (insert (propertize "g repeat search, RET open session\n\n"
                        'face 'zerostack-muted-face))
    (if results
        (dolist (result results)
          (zerostack-session-search--insert-result result))
      (insert (propertize "No matching saved conversations.\n"
                          'face 'zerostack-muted-face)))
    (goto-char (point-min))
    (when-let ((window (get-buffer-window (current-buffer) 0)))
      (set-window-point window (point-min)))))

(defun zerostack-session-search--insert-result (result)
  "Insert one semantic session search RESULT."
  (let ((start (point))
        (id (or (plist-get result :id) ""))
        (title (or (plist-get result :title) "(untitled)"))
        (cwd (or (plist-get result :cwd) ""))
        (score (or (plist-get result :score) 0))
        (text (or (plist-get result :text) "")))
    (insert (propertize (make-string 72 ?─) 'face 'zerostack-muted-face))
    (insert "\n")
    (insert (propertize (format "Session %s  %s\n" (substring id 0 (min 8 (length id))) title)
                        'face 'zerostack-heading-face))
    (insert (propertize (format "%s  relevance %.3f\n" cwd score)
                        'face 'zerostack-muted-face))
    (insert text "\n\n")
    (add-text-properties
     start (point)
     `(mouse-face highlight
                  help-echo "RET opens this zerostack session"
                  keymap ,zerostack-session-search-mode-map
                  follow-link t
                  zerostack-session-search-result ,result))))

(defun zerostack-session-search--result-at-point (&optional event)
  "Return the semantic search result at point or mouse EVENT."
  (when (eventp event)
    (posn-set-point (event-end event)))
  (get-text-property (point) 'zerostack-session-search-result))

(defun zerostack-session-search-open-at-point (&optional event)
  "Open the semantic search result at point or mouse EVENT."
  (interactive (list last-nonmenu-event))
  (if-let ((result (zerostack-session-search--result-at-point event)))
      (zerostack-board--open-session
       (list :type 'session :host zerostack--host
             :id (plist-get result :id)
             :title (plist-get result :title)
             :cwd (plist-get result :cwd)))
    (message "No semantic session search result at point")))

(defun zerostack-session-search-refresh ()
  "Repeat the current semantic saved-session search."
  (interactive)
  (if zerostack-session-search--query
      (zerostack-session-search zerostack-session-search--query zerostack--host)
    (message "No semantic session search query")))

(define-key zerostack-session-search-mode-map (kbd "g") #'zerostack-session-search-refresh)
(define-key zerostack-session-search-mode-map (kbd "RET") #'zerostack-session-search-open-at-point)
(define-key zerostack-session-search-mode-map [mouse-2] #'zerostack-session-search-open-at-point)

(defun zerostack--config-command (&rest args)
  "Run `zerostack config' with ARGS and return trimmed stdout."
  (if zerostack--config-command-function
      (string-trim (apply zerostack--config-command-function args))
    (with-temp-buffer
      (let ((status (apply #'call-process zerostack-command nil t nil "config" args)))
        (unless (zerop status)
          (user-error "zerostack config %s exited with %s: %s"
                      (string-join args " ")
                      status
                      (string-trim (buffer-string)))))
      (string-trim (buffer-string)))))

(defun zerostack--config-lines (&rest args)
  "Run `zerostack config' with ARGS and return non-empty output lines."
  (split-string (apply #'zerostack--config-command args) "\n" t "[[:space:]]+"))

(defun zerostack--read-provider (&optional prompt default)
  "Read a provider name using zerostack config completion."
  (let ((providers (zerostack--config-lines "providers")))
    (unless providers
      (user-error "No zerostack providers available"))
    (completing-read (or prompt "Provider: ") providers nil t nil nil default)))

(defun zerostack--model-choices (&optional provider)
  "Return discovered models for PROVIDER, or nil if discovery fails.
Keep manual model entry available without credentials or a listing endpoint."
  (condition-case err
      (if (and provider (not (string-empty-p provider)))
          (zerostack--config-lines "models" provider)
        (zerostack--config-lines "models"))
    (error
     (message "Model discovery unavailable; enter a model ID manually: %s"
              (error-message-string err))
     nil)))

(defun zerostack--read-model (&optional provider default)
  "Read a model id for PROVIDER, allowing manual entry."
  (let ((models (zerostack--model-choices provider)))
    (completing-read (if (and provider (not (string-empty-p provider)))
                         (format "Model for %s: " provider)
                       "Model: ")
                     models nil nil nil nil default)))

(defun zerostack-board-set-default-provider ()
  "Switch the persisted default zerostack provider."
  (interactive)
  (let* ((provider (zerostack--read-provider "Default provider: "))
         (output (zerostack--config-command "set-provider" provider)))
    (zerostack-board-refresh)
    (message "zerostack default %s" (replace-regexp-in-string "\n" ", " output))))

(defun zerostack-board-set-default-model ()
  "Switch the persisted default zerostack model."
  (interactive)
  (let* ((model (zerostack--read-model nil nil))
         (output (zerostack--config-command "set-model" model)))
    (zerostack-board-refresh)
    (message "zerostack default %s" (replace-regexp-in-string "\n" ", " output))))

(defun zerostack-board-set-default-reasoning-effort ()
  "Save the reasoning effort for new sessions started from Emacs."
  (interactive)
  (let* ((fields (cdr zerostack-board--snapshot))
         (levels (if (plist-member fields :reasoning-efforts)
                     (plist-get fields :reasoning-efforts)
                   zerostack--default-reasoning-effort-levels))
         (inherit "Use zerostack defaults")
         (current zerostack-default-reasoning-effort)
         (default (cond ((member current levels) current)
                        ((and (equal current "off") (member "none" levels)) "none")
                        (t inherit)))
         (choice (completing-read "Default reasoning effort for new Emacs sessions: "
                                  (cons inherit levels) nil t nil nil default)))
    (customize-save-variable 'zerostack-default-reasoning-effort
                             (unless (equal choice inherit) choice))
    (zerostack-board-refresh)))
(defun zerostack-board-set-default-subagent-provider ()
  "Switch the persisted default zerostack subagent provider."
  (interactive)
  (let* ((provider (zerostack--read-provider "Default subagent provider: "))
         (output (zerostack--config-command "set-subagent-provider" provider)))
    (zerostack-board-refresh)
    (message "zerostack subagent default %s" (replace-regexp-in-string "\n" ", " output))))

(defun zerostack-board-set-default-subagents ()
  "Enable or disable subagents by default."
  (interactive)
  (let* ((fields (cdr zerostack-board--snapshot))
         (enabled (not (plist-get fields :subagents-enabled)))
         (output (zerostack--config-command "set-subagents" (if enabled "true" "false"))))
    (zerostack-board-refresh)
    (message "zerostack default %s" (replace-regexp-in-string "\n" ", " output))))

(defun zerostack--read-subagent-models (provider defaults)
  "Read permissible subagent models for PROVIDER, initially DEFAULTS."
  (let* ((quick (zerostack--config-lines "quick-models"))
         (models (zerostack--model-choices provider))
         (choices (delete-dups (append quick models defaults)))
         (initial (and defaults (concat (string-join defaults ",") ","))))
    (completing-read-multiple
     "Permitted subagent models: " choices nil nil initial)))

(defun zerostack-board-set-default-subagent-models ()
  "Set the persisted permissible subagent model list."
  (interactive)
  (let* ((fields (cdr zerostack-board--snapshot))
         (provider (or (plist-get fields :subagent-provider)
                       (plist-get fields :provider)))
         (defaults (or (plist-get fields :subagent-models)
                       (list (plist-get fields :subagent-model))))
         (models (zerostack--read-subagent-models provider defaults)))
    (unless models
      (user-error "At least one subagent model is required"))
    (let ((output (apply #'zerostack--config-command "set-subagent-models" models)))
      (zerostack-board-refresh)
      (message "zerostack permissible %s" (replace-regexp-in-string "\n" ", " output)))))

(defun zerostack-board--config-label (value fallback)
  "Return display label for a board config VALUE."
  (let ((text (and value (format "%s" value))))
    (if (and text (not (string-empty-p text))) text fallback)))

(defun zerostack-board--insert-config-button (label action)
  "Insert a board config button LABEL that calls ACTION."
  (insert-text-button label
                      'action (lambda (_) (call-interactively action))
                      'follow-link t
                      'face 'zerostack-link-face
                      'help-echo "RET selects this zerostack default"))

(defun zerostack-board--reasoning-effort-label (fields)
  "Return the new-session reasoning effort label for board FIELDS."
  (let ((override zerostack-default-reasoning-effort)
        (configured (plist-get fields :reasoning-effort))
        (levels (plist-get fields :reasoning-efforts)))
    (concat "effort "
            (cond (override
                   (concat override
                           (when (and (plist-member fields :reasoning-efforts)
                                      (not (member (if (equal override "off") "none" override)
                                                   levels)))
                             " (unsupported)")))
                  (configured (concat configured " (config)"))
                  ((and (plist-member fields :reasoning-efforts) (not levels)) "unsupported")
                  (t "auto")))))
(defun zerostack-board--insert-config-controls (snapshot)
  "Insert clickable default settings for main sessions and subagents."
  (let ((fields (cdr snapshot)))
    (insert "Main: ")
    (zerostack-board--insert-config-button
     (zerostack-board--config-label (plist-get fields :provider) "provider")
     #'zerostack-board-set-default-provider)
    (insert " / ")
    (zerostack-board--insert-config-button
     (zerostack-board--config-label (plist-get fields :model) "model")
     #'zerostack-board-set-default-model)
    (insert " / ")
    (zerostack-board--insert-config-button
     (zerostack-board--reasoning-effort-label fields)
     #'zerostack-board-set-default-reasoning-effort)
    (insert "\nSubagents: ")
    (zerostack-board--insert-config-button
     (if (plist-get fields :subagents-enabled) "on" "off")
     #'zerostack-board-set-default-subagents)
    (insert " / ")
    (zerostack-board--insert-config-button
     (zerostack-board--config-label (plist-get fields :subagent-provider) "provider")
     #'zerostack-board-set-default-subagent-provider)
    (insert " / ")
    (zerostack-board--insert-config-button
     (format "models [%s]"
             (string-join
              (or (plist-get fields :subagent-models)
                  (list (zerostack-board--config-label
                         (plist-get fields :subagent-model) "model")))
              ", "))
     #'zerostack-board-set-default-subagent-models))
  (insert "\n"))

(defvar zerostack-board--busy-parents nil
  "Ancestors of busy sessions in the snapshot being rendered.")

(defun zerostack-board--busy-p (session)
  "Return non-nil if SESSION is running or waiting for the user."
  (and (plist-get session :alive)
       (member (plist-get session :activity)
               '("running" "waiting-permission" "waiting-input"))))

(defun zerostack-board--busy-ancestors (sessions)
  "Find parents that must stay visible to reach busy SESSIONS."
  (let ((parents (make-hash-table :test 'equal))
        (visible (make-hash-table :test 'equal)))
    (dolist (session sessions)
      (when-let* ((parent (plist-get session :parent-session-id)))
        (puthash (plist-get session :id) parent parents)))
    (dolist (session sessions)
      (when (zerostack-board--busy-p session)
        (let ((parent (plist-get session :parent-session-id)))
          (while (and parent (not (gethash parent visible)))
            (puthash parent t visible)
            (setq parent (gethash parent parents))))))
    visible))

(defun zerostack-board--keep-visible-p (session)
  (or (zerostack-board--busy-p session)
      (and zerostack-board--busy-parents
           (gethash (plist-get session :id) zerostack-board--busy-parents))))

(defun zerostack-board--busy-worktree-p (worktree)
  (cl-some #'zerostack-board--keep-visible-p (plist-get worktree :sessions)))

(defun zerostack-board--page (items predicate limit)
  "Return (ROWS . TOTAL) with busy ITEMS first and up to LIMIT other items.
TOTAL counts only items subject to pagination, not those matching PREDICATE."
  (let (busy others (total 0))
    (dolist (item items)
      (if (funcall predicate item)
          (push item busy)
        (when (< total limit) (push item others))
        (cl-incf total)))
    (cons (nconc (nreverse busy) (nreverse others)) total)))

(defvar zerostack--track-watch-timer nil)
(defvar zerostack--track-watch-process nil)
(defvar zerostack--track-watch-unread nil)
(defvar zerostack--track-watch-error nil)

(defun zerostack--track-watch-update (tracks)
  "Announce newly unread findings without acknowledging them on the host."
  (let (unread titles)
    (dolist (track tracks)
      (when (plist-get track :unread)
        (let ((key (cons (plist-get track :id)
                         (plist-get (car (last (plist-get track :history))) :at))))
          (push key unread)
          (unless (member key zerostack--track-watch-unread)
            (push (plist-get track :title) titles)))))
    (unless (equal unread zerostack--track-watch-unread)
      (setq zerostack--track-watch-unread unread)
      (zerostack-board--refresh-if-visible))
    (when titles
      (message "Zerostack · %d new track update%s: %s  (C-c z)"
               (length titles) (if (cdr titles) "s" "")
               (truncate-string-to-width (string-join (nreverse titles) ", ") 100 nil nil "…")))))

(defun zerostack--track-watch-poll ()
  ;; Let the local CLI resolve the owner. Never schedule work from Emacs.
  (unless (process-live-p zerostack--track-watch-process)
    (with-current-buffer (get-buffer-create " *zerostack track watch*")
      (setq zerostack--track-watch-process
            (zerostack--remote-request
             nil '("track" "list")
             (lambda (out err)
               (if err
                   (unless zerostack--track-watch-error
                     (setq zerostack--track-watch-error t)
                     (message "Zerostack track watch: %s" err))
                 (setq zerostack--track-watch-error nil)
                 (zerostack--track-watch-update
                  (plist-get (json-parse-string out :object-type 'plist :array-type 'list
                                                :null-object nil :false-object nil) :tracks)))))))))

;;;###autoload
(define-minor-mode zerostack-track-watch-mode
  "Report new unread track findings in the echo area, polling once a minute.
This may use SSH. It never runs checks or acknowledges findings."
  :global t :group 'zerostack
  (when zerostack--track-watch-timer (cancel-timer zerostack--track-watch-timer))
  (if zerostack-track-watch-mode
      (setq zerostack--track-watch-timer (run-at-time 0 60 #'zerostack--track-watch-poll))
    (when-let* ((buffer (get-buffer " *zerostack track watch*"))) (kill-buffer buffer))
    (when (process-live-p zerostack--track-watch-process) (delete-process zerostack--track-watch-process))
    (setq zerostack--track-watch-process nil zerostack--track-watch-timer nil
          zerostack--track-watch-unread nil zerostack--track-watch-error nil)))

(defun zerostack--agent-host ()
  "Resolve the global agent host locally, even from a TRAMP buffer."
  (let ((default-directory (expand-file-name "~" "/")))
    (with-temp-buffer
      (unless (zerop (call-process zerostack-command nil t nil "agent" "host"))
        (user-error "Cannot resolve agent host: %s" (string-trim (buffer-string))))
      (let ((host (plist-get (json-parse-string (buffer-string) :object-type 'plist) :host)))
        (unless (stringp host) (user-error "Missing agent host"))
        (unless (equal host "localhost") host)))))

(defun zerostack--agent-request (host args &optional callback)
  "Run ARGS on the configured owner HOST, never following a second redirect."
  (zerostack--remote-request
   host (cons "--on-agent-host" args)
   (lambda (output err)
     (if err (message "Zerostack: %s" err)
       (let ((result (json-parse-string output :object-type 'plist)))
         (if callback (funcall callback result)
           (message "Track %s: %s" (cadr args)
                    (pcase (plist-get result :dispatch)
                      ("busy" "agent busy; still due")
                      ("accepted" "check started")
                      ("skipped" "no longer due")
                      (_ "saved")))))
       (zerostack-board--refresh-if-visible)))))

;;;###autoload
(defun zerostack-agent ()
  "Open the persistent personal agent on its configured host."
  (interactive)
  (let ((host (zerostack--agent-host)))
    (zerostack--agent-request
     host '("agent" "start")
     (lambda (meta)
       (zerostack-board--open-session
        (list :type 'session :title "Personal agent" :host host
              :id (plist-get meta :session) :socket (plist-get meta :socket)
              :cwd (plist-get meta :path)))))))

(defun zerostack--track-autonomy ()
  (completing-read "Autonomy: " '("notify" "investigate") nil t nil nil "notify"))

(defvar-local zerostack--handoffs-in-flight nil)
(defvar-local zerostack--handoff-retry nil)

(defun zerostack--retry-handoffs (reason)
  "Ask the same source to replay still-pending drafts after a failed transfer."
  (unless (timerp zerostack--handoff-retry)
    (message "Track handoff pending, will retry: %s" reason)
    (let ((chat (current-buffer)) (connection zerostack--process))
      (setq zerostack--handoff-retry
            (run-at-time
             60 nil
             (lambda ()
               (when (buffer-live-p chat)
                 (with-current-buffer chat
                   (when (eq connection zerostack--process)
                     (setq zerostack--handoff-retry nil)
                     (when (or zerostack--btw-source (process-live-p connection)) (zerostack--request 'track-retry)))))))))))

(defun zerostack--handoff-session ()
  "A BTW proposal belongs to the source session, not a new identity."
  (if (buffer-live-p zerostack--btw-source)
      (buffer-local-value 'zerostack--session zerostack--btw-source)
    zerostack--session))

(defun zerostack--relay-handoff (event)
  "Relay a permission-checked draft.  Only the local CLI selects the owner."
  (let* ((connection (or zerostack--btw-source zerostack--process))
         (session (zerostack--handoff-session))
         (id (plist-get event :id)) (payload (plist-get event :proposal))
         (draft (and (stringp payload) (<= (string-bytes payload) 131072)
                     (json-parse-string payload :object-type 'plist))))
    (unless (and (stringp id) (stringp session) (equal session (plist-get event :session))
                 (equal id (plist-get draft :id)) (equal session (plist-get draft :session)))
      (error "Invalid track handoff for this session"))
    (unless (member id zerostack--handoffs-in-flight)
      (push id zerostack--handoffs-in-flight)
      (condition-case problem
          (zerostack--remote-request
           nil (append (list "track-handoff" "relay" session)
                       (when zerostack--host (list (concat "--source=" zerostack--host))))
           (lambda (out err)
             (when (and (eq connection (or zerostack--btw-source zerostack--process))
                        (equal session (zerostack--handoff-session)))
               (setq zerostack--handoffs-in-flight (delete id zerostack--handoffs-in-flight))
               (let ((receipt (and (not err) (ignore-errors (json-parse-string out :object-type 'plist)))))
                 (if (and (equal id (plist-get receipt :track_id))
                          (equal session (plist-get receipt :session)))
                     (progn
                       (zerostack--request 'track-ack :id id)
                       (zerostack-board--refresh-if-visible))
                   (zerostack--retry-handoffs (or err "missing owner receipt"))))))
           nil payload)
        (error
         (setq zerostack--handoffs-in-flight (delete id zerostack--handoffs-in-flight))
         (zerostack--retry-handoffs (error-message-string problem)))))))

(defun zerostack-board--track-time (value)
  (if value (format-time-string "%Y-%m-%d %H:%M %Z" (date-to-time value)) "never"))

(defun zerostack-board--insert-track (host track)
  (let* ((status (plist-get track :status))
         (unread (plist-get track :unread))
         (latest (car (last (plist-get track :history))))
         (item (list :type 'track :host host :id (plist-get track :id) :track track)))
    (zerostack-board--insert-row
     (format "  %s %s   %s · %s%s%s"
             (if unread "●" " ") (plist-get track :title) (plist-get track :autonomy)
             (if (equal status "active")
                 (concat "next " (zerostack-board--track-time (plist-get track :next_check)))
               status)
             (if-let* ((every (plist-get track :interval))) (concat " · every " every) "")
             (if (plist-get track :run_id) " · pending" ""))
     (and unread 'zerostack-bold-face) item)
    (when latest
      (zerostack-board--insert-row
       (concat "    " (truncate-string-to-width
                       (zerostack-board--one-line (plist-get latest :text)) 120 nil nil "…"))
       'zerostack-muted-face item))))

(defun zerostack-board--insert-tracks (snapshot)
  "Select one owner's data, even when other machines return their own tracks."
  (let* ((host (plist-get (cdr snapshot) :agent-host))
         (machine (and host (zerostack-board--machine host)))
         (owner (if host (and machine (zerostack-machine-snapshot machine)) snapshot))
         (data (plist-get (cdr owner) :tracks-json))
         (err (cond ((and host (not machine)) "host not enabled")
                    ((and machine (zerostack-machine-error machine))
                     (if data "unreachable · stale" "unreachable"))
                    ((plist-get (cdr owner) :agent-host) "not the owner; check remote configuration")
                    ((plist-get (cdr owner) :tracks-error))
                    ((and host owner (not data)) "host does not support tracks"))))
    (when (or host data err)
      (insert (propertize (concat "Tracks" (if host (concat " · " host) "")) 'face 'zerostack-heading-face)
              (propertize "   a agent · RET details · t actions" 'face 'zerostack-muted-face))
      (cond (err (insert (propertize (concat "   " err) 'face 'zerostack-error-face)))
            ((not owner) (insert "   connecting…")))
      (insert "\n")
      (when data
        (condition-case problem
            (let* ((tracks (json-parse-string data :object-type 'plist :array-type 'list
                                             :null-object nil :false-object nil))
                   (done 0))
              (dolist (track tracks)
                (if (and (equal (plist-get track :status) "completed")
                         (not (plist-get track :unread)) (not zerostack-board--show-completed))
                    (cl-incf done)
                  (zerostack-board--insert-track host track)))
              (when (or (> done 0) zerostack-board--show-completed)
                (insert-text-button (if zerostack-board--show-completed "  Hide completed"
                                      (format "  Show %d completed" done))
                                    'follow-link t 'action
                                    (lambda (_)
                                      (setq zerostack-board--show-completed (not zerostack-board--show-completed))
                                      (zerostack-board--redraw)))
                (insert "\n")))
          (error (insert (format "  Invalid tracks: %s\n" (error-message-string problem))))))
      (insert "\n"))))

(defun zerostack-board--track-link (host id)
  "Link only to an existing session on the indicated machine in this board."
  (let* ((machine (and host (zerostack-board--machine host)))
         (zerostack-board--snapshot (if host (and machine (zerostack-machine-snapshot machine))
                                     zerostack-board--snapshot))
         (zerostack--host host)
         (session (cl-find id (zerostack-board--all-sessions)
                           :key (lambda (s) (plist-get s :id)) :test #'equal))
         (label (format "%s · %s" (or host "localhost") id)))
    (if session
        (let ((link (zerostack-board--session-item session nil)))
          (with-current-buffer standard-output
            (insert-text-button (format "%s  %s" label (plist-get link :title))
                                'follow-link t 'action (lambda (_) (zerostack-board--open-session link)))))
      (princ (concat "Linked session unavailable: " label)))
    (princ "\n")))

(defun zerostack-board--track-details (item)
  (let ((track (plist-get item :track)) (host (plist-get item :host)))
    (with-help-window "*zerostack track*"
      (princ (format "%s  ·  %s  ·  %s\n%s on %s\n\n%s\n\nLast check: %s   Interval: %s\n"
                     (plist-get track :title) (plist-get track :status) (plist-get track :autonomy)
                     (plist-get track :id) (or host "localhost") (plist-get track :instructions)
                     (zerostack-board--track-time (plist-get track :last_check))
                     (or (plist-get track :interval) "once")))
      (when-let* ((origin (plist-get track :origin))
                  (source (plist-get origin :host)))
        (zerostack-board--track-link (unless (equal source "localhost") source)
                                     (plist-get origin :session)))
      (dolist (id (plist-get track :sessions))
        (zerostack-board--track-link host id))
      (dolist (entry (reverse (plist-get track :history)))
        (princ (format "\n%s\n%s\n" (zerostack-board--track-time (plist-get entry :at)) (plist-get entry :text)))))))

(defun zerostack-board-track-action ()
  "Check, edit, snooze or change the state of the track at point."
  (interactive)
  (let* ((item (zerostack-board--item-at-point)) (track (plist-get item :track)))
    (unless track (user-error "Select a track first"))
    (let* ((host (zerostack--agent-host))
           (action (completing-read "Track: " '("check" "dismiss" "snooze" "pause" "resume" "complete"
                                                "autonomy" "interval" "instructions" "title") nil t))
           (edit (member action '("autonomy" "interval" "instructions" "title")))
           (args (list "track" (if edit "update" action) (plist-get track :id))))
      (unless (equal host (plist-get item :host)) (user-error "Agent host changed; refresh the board"))
      (zerostack--agent-request
       host (append args
                    (cond ((equal action "snooze") (list (read-string "Until (2h, 1d, RFC 3339): ")))
                          (edit (list (concat "--" action "="
                                              (if (equal action "autonomy") (zerostack--track-autonomy)
                                                (read-string (concat action ": ")
                                                             (plist-get track (intern (concat ":" action))))))))))))))

(defun zerostack-board--render (snapshot)
  "Render board SNAPSHOT as a tree."
  (unless (eq (car-safe snapshot) 'zerostack-board)
    (error "not a zerostack board snapshot: %S" snapshot))
  (let ((inhibit-read-only t)
        (zerostack-board--forced-fold nil))
    (setq-local zerostack-board--session-cache nil)
    (setq-local zerostack-board--chat-buffer-cache nil)
    (erase-buffer)
    (insert (propertize "zerostack board\n" 'face 'zerostack-heading-face))
    (insert (propertize "g refresh, l login, S search sessions, j jump, o open, A attention, TAB fold, RET open, c create, d describe, R restart idle, s stop, x trash\n" 'face 'zerostack-muted-face))
    (when zerostack-board--machines
      (insert (propertize "Local defaults  " 'face 'zerostack-muted-face)))
    (zerostack-board--insert-config-controls snapshot)
    (insert "\n")
    (zerostack-board--insert-tracks snapshot)
    (zerostack-board--insert-attention snapshot)
    (when (and (not zerostack-board--machines)
               (eq (plist-get (cdr snapshot) :linger) 'off))
      (zerostack-board--insert-linger-warning
       (plist-get (cdr snapshot) :linger-user) nil))
    (if (not zerostack-board--machines)
        (zerostack-board--insert-tree snapshot)
      (insert (propertize "TAB fold · S-TAB all · C-u TAB expands a subtree · C-u 1/2/3 depth  ·  c on an SSH host selects a directory  ·  R restarts idle sessions on one machine\n"
                          'face 'zerostack-muted-face))
      (zerostack-board--insert-machine (make-zerostack-machine :snapshot snapshot))
      (mapc #'zerostack-board--insert-machine zerostack-board--machines))))

(defun zerostack-board--insert-linger-warning (user host)
  "Warn that USER's daemons on HOST stop when the last login session ends."
  (insert "  ")
  (insert (propertize
           "⚠ no linger" 'face 'zerostack-warning-face
           'help-echo "systemd ends this user manager, and every unit under it, when the last login session closes"))
  (insert (propertize
           (format "  daemons stop when the last session closes; run: loginctl enable-linger %s%s"
                   (or user "$USER") (if host (format " on %s" host) ""))
           'face 'zerostack-muted-face))
  (insert "\n"))

(defun zerostack-board--insert-machine (machine)
  (let* ((zerostack--host (zerostack-machine-host machine))
         (snapshot (zerostack-machine-snapshot machine))
         (err (zerostack-machine-error machine))
         (fold-key (zerostack-board--machine-fold-key zerostack--host))
         (mode (zerostack-board--effective-fold fold-key 'machine nil))
         (folded (eq mode 'folded))
         (glyph (zerostack-board--fold-glyph mode))
         (fold-prop (list :key fold-key :kind 'machine :mode mode :children t))
         (start (point)))
    (insert "\n")
    (zerostack-board--insert-row
     (format "%s %s   %s" glyph (or zerostack--host "Local")
             (cond (err (if snapshot "unreachable · stale" "unreachable"))
                   ((zerostack-machine-process machine) "refreshing…")
                   (t (let* ((zerostack-board--snapshot snapshot)
                             (sessions (zerostack-board--all-sessions)))
                        (concat (if zerostack--host "● connected   " "")
                                (zerostack-board--summarize-sessions sessions))))))
     (if err 'zerostack-error-face 'zerostack-heading-face)
     (list :type 'machine :host zerostack--host)
     fold-prop)
    (when err
      (insert "  ")
      (insert-text-button "Retry" 'follow-link t 'action
                          (lambda (_) (zerostack-board--refresh-machine machine)
                            (zerostack-board--redraw)))
      (insert "  " (propertize (truncate-string-to-width
                                 (zerostack-board--one-line err) 100 nil nil "…")
                                 'help-echo err) "\n"))
    (when (eq (plist-get (cdr snapshot) :linger) 'off)
      (zerostack-board--insert-linger-warning
       (plist-get (cdr snapshot) :linger-user) zerostack--host))
    (when (and snapshot (not folded))
      (let ((zerostack-board--forced-fold (zerostack-board--children-forced mode)))
        (zerostack-board--insert-tree snapshot)))
    (put-text-property start (point) 'zerostack-machine zerostack--host)))

(defun zerostack-board--root-folds ()
  "Return (KEY . KIND) entries for the board's top-level groups."
  (if zerostack-board--machines
      (cons (cons (zerostack-board--machine-fold-key nil) 'machine)
            (mapcar (lambda (machine)
                      (cons (zerostack-board--machine-fold-key
                             (zerostack-machine-host machine))
                            'machine))
                    zerostack-board--machines))
    (let ((snapshot zerostack-board--snapshot)
          entries)
      (when (plist-get (cdr snapshot) :projects)
        (push (cons (zerostack-board--fold-key "category" nil "projects")
                    'category)
              entries))
      (when (or (plist-get (cdr snapshot) :loose-workspaces)
                (zerostack-board--pinned-workspaces snapshot))
        (push (cons (zerostack-board--fold-key "category" nil "workspaces")
                    'category)
              entries))
      (when (plist-get (cdr snapshot) :missing-directories)
        (push (cons (zerostack-board--fold-key "category" nil "missing")
                    'category)
              entries))
      entries)))

(defun zerostack-board--set-depth (depth)
  "Set the board's global fold DEPTH and clear per-node overrides."
  (setq-local zerostack-board--depth depth)
  (clrhash (zerostack-board--ensure-folds))
  (zerostack-board--save-folds)
  (zerostack-board--redraw)
  (message "Board depth %d" depth))

(defun zerostack-board-toggle (&optional arg)
  "Cycle the fold state of the row at point.
Without a prefix, cycle folded, children, and subtree.  A numeric prefix
1, 2, or 3 sets the board depth.  Other positive prefixes expand the
subtree; negative prefixes collapse it."
  (interactive "P")
  (let ((numeric (and arg (prefix-numeric-value arg))))
    (cond
     ((and numeric (<= 1 numeric 3))
      (zerostack-board--set-depth numeric))
     (t
      (let ((fold (get-text-property (point) 'zerostack-board-fold)))
        (unless fold
          (user-error "Nothing to fold at point"))
        (let ((key (plist-get fold :key))
              (mode (plist-get fold :mode)))
          (cond
           ((and numeric (< numeric 0))
            (zerostack-board--set-fold key 'folded)
            (zerostack-board--redraw))
           ((and numeric (> numeric 3))
            (zerostack-board--set-fold key 'subtree)
            (zerostack-board--redraw))
           (t
            (let ((next (pcase mode
                          ('open 'folded)
                          ('auto 'children)
                          ('folded 'children)
                          ('children 'subtree)
                          ('subtree 'folded)
                          (_ 'folded))))
              (zerostack-board--set-fold key next)
              (zerostack-board--redraw))))))))))

(defun zerostack-board-toggle-all ()
  "Fold or expand every top-level group on the board."
  (interactive)
  (let* ((entries (zerostack-board--root-folds))
         (all-folded
          (cl-every (lambda (entry)
                      (eq (zerostack-board--effective-fold (car entry) (cdr entry) nil)
                          'folded))
                    entries)))
    (when entries
      (let ((folds (zerostack-board--ensure-folds)))
        (dolist (entry entries)
          (puthash (car entry) (if all-folded 'subtree 'folded) folds)))
      (zerostack-board--save-folds)
      (zerostack-board--redraw)
      (message "%s board" (if all-folded "Expanded" "Folded")))))

(defun zerostack-board-toggle-machine ()
  "Fold or expand the machine containing point, or toggle the row at point."
  (interactive)
  (let* ((props (text-properties-at (point)))
         (machine-p (plist-member props 'zerostack-machine))
         (host (and machine-p (plist-get props 'zerostack-machine)))
         (fold (get-text-property (point) 'zerostack-board-fold))
         (key (if machine-p
                  (zerostack-board--machine-fold-key host)
                (and fold (plist-get fold :key))))
         (kind (if machine-p 'machine (and fold (plist-get fold :kind)))))
    (if (and key (eq kind 'machine))
        (let* ((mode (zerostack-board--effective-fold key 'machine nil))
               (next (if (eq mode 'folded) 'open 'folded)))
          (zerostack-board--set-fold key next)
          (zerostack-board--redraw)
          (goto-char (point-min))
          (while (and (not (eobp))
                      (not (equal (zerostack-board--item-at-point)
                                  (list :type 'machine :host host))))
            (forward-line 1)))
      (zerostack-board-toggle))))

(defun zerostack-board-reset-folds ()
  "Clear saved board folds and depth, restoring defaults."
  (interactive)
  (unless (derived-mode-p 'zerostack-board-mode)
    (user-error "Not in a zerostack board buffer"))
  (setq-local zerostack-board--folds (make-hash-table :test 'equal))
  (setq-local zerostack-board--depth nil)
  (when (hash-table-p zerostack-board--session-limits)
    (clrhash zerostack-board--session-limits))
  (zerostack-board--save-folds)
  (zerostack-board--redraw)
  (message "Board folds reset"))

(defun zerostack-board--insert-category (name label count sessions body)
  "Insert foldable category NAME labelled LABEL with COUNT, SESSIONS, and BODY."
  (let* ((fold-key (zerostack-board--fold-key "category" zerostack--host name))
         (mode (zerostack-board--effective-fold fold-key 'category nil))
         (glyph (zerostack-board--fold-glyph mode))
         (fold-prop (list :key fold-key :kind 'category :mode mode :children t))
         (item (list :type 'category :host zerostack--host :key fold-key
                     :category name)))
    (zerostack-board--insert-row
     (format "%s %s (%d)   %s" glyph label count
             (zerostack-board--summarize-sessions sessions))
     'zerostack-heading-face item fold-prop)
    (unless (eq mode 'folded)
      (let ((zerostack-board--forced-fold (zerostack-board--children-forced mode)))
        (funcall body)))))

(defun zerostack-board--insert-tree (snapshot)
  (let* ((zerostack-board--snapshot snapshot)
         (zerostack-board--busy-parents
          (zerostack-board--busy-ancestors (zerostack-board--all-sessions)))
         (projects (plist-get (cdr snapshot) :projects))
         (loose-workspaces (plist-get (cdr snapshot) :loose-workspaces))
         (missing (plist-get (cdr snapshot) :missing-directories))
         (pinned-workspaces (unless zerostack--host (zerostack-board--pinned-workspaces snapshot)))
         (all-workspaces (append loose-workspaces pinned-workspaces)))
    (if (or projects all-workspaces missing)
        (progn
          (when projects
            (zerostack-board--insert-category
             "projects" "Projects" (length projects)
             (zerostack-board--sessions-of-projects projects)
             (lambda ()
               (dolist (project projects)
                 (zerostack-board--insert-project project)))))
          (when all-workspaces
            (insert "\n")
            (zerostack-board--insert-category
             "workspaces" "Other workspaces" (length all-workspaces)
             (zerostack-board--sessions-of-groups all-workspaces)
             (lambda ()
               (dolist (workspace all-workspaces)
                 (zerostack-board--insert-loose-workspace workspace)))))
          (when missing
            (insert "\n")
            (zerostack-board--insert-category
             "missing" "Missing directories" (length missing)
             (zerostack-board--sessions-of-groups missing)
             (lambda ()
               (zerostack-board--insert-missing-directories missing)))))
      (insert (propertize "no saved sessions\n" 'face 'zerostack-muted-face)))))

(defun zerostack-board--missing-descendant-p (path parent)
  "Return non-nil when PATH is a strict descendant of PARENT."
  (let ((prefix (file-name-as-directory parent)))
    (and (string-prefix-p prefix path)
         (> (length path) (length prefix)))))

(defun zerostack-board--insert-missing-directories (groups)
  "Insert the missing directory GROUPS and their relink actions."
  (dolist (group groups)
    (let* ((path (plist-get group :path))
           (sessions (plist-get group :sessions))
           (descendants (cl-remove-if-not
                         (lambda (entry)
                           (zerostack-board--missing-descendant-p (plist-get entry :path) path))
                         groups))
           (count (length sessions)))
      (insert (format "  %s (%d sessions)  " path count))
      (unless zerostack--host
        (insert-text-button "Relink…" 'follow-link t
                            'action (lambda (_) (zerostack-board--relink path count nil)))
        (when descendants
          (let ((tree-count (+ count (cl-loop for entry in descendants
                                              sum (length (plist-get entry :sessions))))))
            (insert "  ")
            (insert-text-button "Relink directory tree…" 'follow-link t
                                'action (lambda (_) (zerostack-board--relink path tree-count t))))))
      (insert "\n")
      (unless (eq zerostack-board--forced-fold 'folded)
        (dolist (session sessions)
          (insert (format "    %s %s%s\n" (plist-get session :short-id)
                          (plist-get session :title)
                          (if (plist-get session :alive) " [running]" ""))))))))

(defun zerostack-board--relink (old count tree)
  "Relink COUNT sessions from OLD, including descendants when TREE is non-nil."
  (let ((new (expand-file-name (read-directory-name "Relink to directory: " nil nil t))))
    (when (yes-or-no-p (format "Relink %d session(s) from %s to %s%s? Running sessions will stop. "
                               count old new (if tree " (preserve subdirectories)" "")))
      (let ((output (with-temp-buffer
                      (let ((status (apply #'call-process zerostack-command nil '(t t) nil
                                           "board" "relink" old new "--expect-count"
                                           (number-to-string count) (when tree '("--tree")))))
                        (cons status (string-trim (buffer-string)))))))
        (zerostack-board-refresh)
        (unless (equal (car output) 0)
          (user-error "%s" (cdr output)))
        (message "%s" (cdr output))))))

(defun zerostack-board--insert-project (project)
  "Insert one PROJECT node and its children."
  (let* ((worktrees (plist-get project :worktrees))
         (active-worktrees (zerostack-board--active-worktrees worktrees))
         (single-active (and (= (length active-worktrees) 1) (car active-worktrees)))
         (key (format "project:%s" (or (plist-get project :path) "")))
         (fold-key (zerostack-board--fold-key "project" zerostack--host
                                              (plist-get project :path)))
         (limit (zerostack-board--session-limit key))
         (auto (and (not zerostack--host) single-active
                    (not (zerostack-board--busy-worktree-p single-active))
                    (not (zerostack-board--session-limit-set-p key))))
         (mode (zerostack-board--effective-fold fold-key 'project auto))
         (auto-collapsed (eq mode 'auto))
         (page (unless (or auto-collapsed (eq mode 'folded))
                 (zerostack-board--page worktrees #'zerostack-board--busy-worktree-p limit)))
         (face (and single-active
                    (zerostack-board--worktree-face single-active)))
         (item (append (list :type 'project :host zerostack--host
                             :path (plist-get project :path)
                             :repo (plist-get project :repo)
                             :name (plist-get project :name))
                       (when single-active
                         (list :workspace-item
                               (zerostack-board--worktree-item-with-session project single-active)))))
         (glyph (zerostack-board--fold-glyph mode))
         (fold-prop (list :key fold-key :kind 'project :mode mode :children t))
         (summary (when (memq mode '(folded auto))
                    (zerostack-board--summarize-sessions
                     (zerostack-board--sessions-of-groups worktrees)))))
    (if auto-collapsed
        (zerostack-board--insert-project-row
         (format "%s %s project %s  %s"
                 glyph
                 (zerostack-board--alive-marker (plist-get project :alive))
                 (or (plist-get project :name) "")
                 (or (plist-get project :path) ""))
         face
         item
         (list key (length worktrees) 0)
         fold-prop
         summary)
      (zerostack-board--insert-row
       (format "%s %s project %s  %s%s"
               glyph
               (zerostack-board--alive-marker (plist-get project :alive))
               (or (plist-get project :name) "")
               (or (plist-get project :path) "")
               (if summary (format "   %s" summary) ""))
       face
       item
       fold-prop))
    (unless (or auto-collapsed (eq mode 'folded))
      (let ((zerostack-board--forced-fold (zerostack-board--children-forced mode)))
        (dolist (worktree (car page))
          (zerostack-board--insert-worktree project worktree))
        (when (and page (> (cdr page) limit))
          (zerostack-board--insert-load-more key (cdr page) limit))))))

(defun zerostack-board--insert-worktree (project worktree)
  "Insert one WORKTREE node and its session children."
  (let* ((branch (plist-get worktree :branch))
         (description (zerostack-board--one-line (plist-get worktree :description)))
         (path (or (plist-get worktree :path) ""))
         (path-marker (zerostack-board--path-marker path))
         (sessions (plist-get worktree :sessions))
         (active (zerostack-board--active-sessions sessions))
         (single-active (and (= (length active) 1) (car active)))
         (key (format "worktree:%s" path))
         (fold-key (zerostack-board--fold-key "worktree" zerostack--host path))
         (auto (and (not zerostack--host) single-active
                    (not (cl-some #'zerostack-board--keep-visible-p sessions))
                    (not (zerostack-board--session-limit-set-p key))))
         (mode (zerostack-board--effective-fold fold-key 'worktree auto))
         (auto-collapsed (eq mode 'auto))
         (glyph (zerostack-board--fold-glyph mode))
         (fold-prop (list :key fold-key :kind 'worktree :mode mode :children t))
         (summary (when (memq mode '(folded auto))
                    (zerostack-board--summarize-sessions sessions)))
         (inline-load-more (and auto-collapsed
                                sessions
                                (list key (length sessions) 0)))
         (label (format "  %s %s %s  %s  "
                        glyph
                        (zerostack-board--alive-marker (plist-get worktree :alive))
                        (if (and description (not (string-empty-p description)))
                            description
                          "(no description)")
                        (if (and branch (not (string-empty-p branch))) branch "-")))
         (status (and auto-collapsed (zerostack-board--session-status single-active)))
         (item (append (zerostack-board--worktree-item project worktree)
                       (when single-active
                         (list :session-item (zerostack-board--session-item single-active path))))))
    (zerostack-board--insert-workspace-row
     label
     path-marker
     (or status "")
     item
     (and single-active (zerostack-board--session-face single-active))
     inline-load-more
     fold-prop
     summary)
    (pcase mode
      ('auto (zerostack-board--insert-subagent-children single-active path "    "))
      ('folded nil)
      (_ (let ((zerostack-board--forced-fold (zerostack-board--children-forced mode)))
           (zerostack-board--insert-session-list key sessions path nil nil))))))

(defun zerostack-board--insert-loose-workspace (workspace)
  "Insert one non-Git WORKSPACE and its session children."
  (let* ((path (or (plist-get workspace :path) ""))
         (path-marker (zerostack-board--path-marker path))
         (sessions (plist-get workspace :sessions))
         (active (zerostack-board--active-sessions sessions))
         (single-active (and (= (length active) 1) (car active)))
         (key (format "workspace:%s" path))
         (fold-key (zerostack-board--fold-key "workspace" zerostack--host path))
         (auto (and (not zerostack--host) single-active
                    (not (cl-some #'zerostack-board--keep-visible-p sessions))
                    (not (zerostack-board--session-limit-set-p key))))
         (mode (zerostack-board--effective-fold fold-key 'workspace auto))
         (auto-collapsed (eq mode 'auto))
         (glyph (zerostack-board--fold-glyph mode))
         (fold-prop (list :key fold-key :kind 'workspace :mode mode :children t))
         (summary (when (memq mode '(folded auto))
                    (zerostack-board--summarize-sessions sessions)))
         (item (append (list :type 'workspace :host zerostack--host
                             :path path)
                       (when single-active
                         (list :session-item (zerostack-board--session-item single-active path)))))
         (inline-load-more (and auto-collapsed
                                sessions
                                (list key (length sessions) 0)))
         (status (and auto-collapsed (zerostack-board--session-status single-active))))
    (zerostack-board--insert-workspace-row
     (format "  %s %s workspace  "
             glyph
             (zerostack-board--alive-marker (plist-get workspace :alive)))
     path-marker
     (or status "")
     item
     (and single-active (zerostack-board--session-face single-active))
     inline-load-more
     fold-prop
     summary)
    (pcase mode
      ('auto (zerostack-board--insert-subagent-children single-active path "    "))
      ('folded nil)
      (_ (let ((zerostack-board--forced-fold (zerostack-board--children-forced mode)))
           (zerostack-board--insert-session-list key sessions path nil nil))))))

(defun zerostack-board--active-sessions (sessions)
  "Return live SESSIONS."
  (cl-remove-if-not (lambda (session) (plist-get session :alive)) sessions))

(defun zerostack-board--active-worktrees (worktrees)
  "Return WORKTREES with live sessions."
  (cl-remove-if-not
   (lambda (worktree)
     (zerostack-board--active-sessions (plist-get worktree :sessions)))
   worktrees))

(defun zerostack-board--worktree-face (worktree)
  "Return aggregate face for WORKTREE."
  (when-let ((session (or (cl-find-if #'zerostack-board--busy-p (plist-get worktree :sessions))
                          (car (zerostack-board--active-sessions (plist-get worktree :sessions))))))
    (zerostack-board--session-face session)))

(defun zerostack-board--worktree-item (project worktree)
  "Return board item metadata for WORKTREE under PROJECT."
  (list :type 'worktree :host zerostack--host
        :path (or (plist-get worktree :path) "")
        :project-path (plist-get project :path)
        :repo (plist-get project :repo)
        :branch (plist-get worktree :branch)))

(defun zerostack-board--worktree-item-with-session (project worktree)
  "Return WORKTREE item, including its active session when it is singular."
  (let* ((path (or (plist-get worktree :path) ""))
         (active (zerostack-board--active-sessions (plist-get worktree :sessions)))
         (single-active (and (= (length active) 1) (car active))))
    (append (zerostack-board--worktree-item project worktree)
            (when single-active
              (list :session-item (zerostack-board--session-item single-active path))))))

(defun zerostack-board--insert-project-row (text face item load-more &optional fold summary)
  "Insert one project row TEXT with FACE, ITEM metadata, and inline LOAD-MORE."
  (let ((start (point)))
    (insert text)
    (add-text-properties
     start (point)
     `(,@(when face `(face ,face))
       mouse-face highlight
       help-echo "RET opens this zerostack board item"
       keymap ,zerostack-board-mode-map
       follow-link t
       zerostack-board-item ,item
       ,@(when fold `(zerostack-board-fold ,fold))))
    (insert "  ")
    (apply #'zerostack-board--insert-load-more-inline load-more)
    (when summary
      (insert "   " (propertize summary 'face 'zerostack-muted-face)))
    (insert "\n")))

(defun zerostack-board--insert-workspace-row (prefix name suffix item name-face load-more &optional fold summary)
  "Insert a workspace row with NAME optionally styled and LOAD-MORE inline."
  (let ((start (point)))
    (insert prefix name suffix)
    (when name-face
      (add-text-properties start (point) `(face ,name-face)))
    (add-text-properties
     start (point)
     `(mouse-face highlight
                  help-echo "RET opens this zerostack board item"
                  keymap ,zerostack-board-mode-map
                  follow-link t
                  zerostack-board-item ,item
                  ,@(when fold `(zerostack-board-fold ,fold))))
    (when load-more
      (insert "  ")
      (apply #'zerostack-board--insert-load-more-inline load-more))
    (when summary
      (insert "   " (propertize summary 'face 'zerostack-muted-face)))
    (insert "\n")))

(defun zerostack-board--attention-before-p (a b)
  "Return non-nil when attention entry A should sort before B."
  (let* ((sa (plist-get a :session))
         (sb (plist-get b :session))
         (aa (and (plist-get sa :alive) t))
         (ab (and (plist-get sb :alive) t))
         (ta (or (plist-get sa :updated-at) ""))
         (tb (or (plist-get sb :updated-at) ""))
         (ia (or (plist-get sa :id) ""))
         (ib (or (plist-get sb :id) ""))
         (ha (or (plist-get a :host) ""))
         (hb (or (plist-get b :host) "")))
    (cond ((not (eq aa ab)) aa)
          ((not (equal ta tb)) (string> ta tb))
          ((not (equal ia ib)) (string< ia ib))
          (t (string< ha hb)))))

(defun zerostack-board--attention-entries (snapshot)
  "Return attention entries from local SNAPSHOT and loaded remote machines.
Each entry is a plist with :host and :session.  Local entries use a nil host."
  (let (entries)
    (dolist (machine (cons (make-zerostack-machine :snapshot snapshot)
                           zerostack-board--machines))
      (let ((host (zerostack-machine-host machine))
            (data (zerostack-machine-snapshot machine)))
        (when (and data (eq (car-safe data) 'zerostack-board))
          (dolist (session (plist-get (cdr data) :needs-attention))
            (when (listp session)
              (push (list :host host :session session) entries))))))
    (sort entries #'zerostack-board--attention-before-p)))

(defun zerostack-board--insert-attention (snapshot)
  "Insert the global Needs attention queue from SNAPSHOT and remote machines."
  (let ((entries (zerostack-board--attention-entries snapshot)))
    (when entries
      (insert (propertize "needs attention\n" 'face 'zerostack-heading-face))
      (dolist (entry entries)
        (zerostack-board--insert-attention-session
         (plist-get entry :session)
         (plist-get entry :host)))
      (insert "\n"))))

(defun zerostack-board--insert-attention-session (session &optional host)
  "Insert one SESSION that needs attention, tagged with its HOST."
  (let* ((zerostack--host host)
         (cwd (or (plist-get session :cwd) ""))
         (title (zerostack-board--one-line (plist-get session :title)))
         (display-title (if (string-empty-p title) "(untitled)" title))
         (item (plist-put (zerostack-board--session-item session cwd title) :attention t))
         (start (point)))
    (insert (format "    %s%s  %s  "
                    (if host (format "[%s] " host) "")
                    display-title cwd))
    (add-text-properties
     start (point)
     `(mouse-face highlight
                  help-echo "RET opens this zerostack session"
                  keymap ,zerostack-board-mode-map
                  follow-link t
                  zerostack-board-item ,item))
    (zerostack-board--insert-dismiss-button item)
    (insert "\n")))

(defun zerostack-board--insert-dismiss-button (session)
  "Insert a dismiss button for SESSION."
  (insert-text-button "dismiss"
                      'action (lambda (_)
                                (zerostack-board--dismiss-attention session))
                      'follow-link t
                      'help-echo "Remove this session from Needs attention"))

(defun zerostack-board--dismiss-attention (session)
  "Dismiss SESSION from the Needs attention section."
  (let ((id (plist-get session :id)))
    (unless id
      (user-error "Session has no id"))
    (if-let* ((host (plist-get session :host)))
        (zerostack-board--remote-action host (list "--emacs-dismiss-attention" id))
      (with-temp-buffer
        (let ((status (call-process zerostack-command nil t nil "--emacs-dismiss-attention" id)))
          (unless (zerop status)
            (user-error "zerostack --emacs-dismiss-attention exited with %s: %s"
                        status
                        (string-trim (buffer-string))))))
      (zerostack-board-refresh))))

(defun zerostack-board--remote-action (host args)
  (zerostack--remote-request
   host args (lambda (_output err)
               (when err (message "Zerostack: %s" err))
               (zerostack-board-refresh))))

(defun zerostack-board--insert-session-list (key sessions worktree-path &optional suppress-load-more subdued-session-id)
  "Insert paginated SESSIONS for KEY under WORKTREE-PATH."
  (let* ((roots (cl-remove-if (lambda (session)
                                (plist-get session :parent-session-id))
                              sessions))
         (limit (zerostack-board--session-limit key))
         (page (zerostack-board--page roots #'zerostack-board--keep-visible-p limit)))
    (dolist (session (car page))
      (unless (equal (plist-get session :id) subdued-session-id)
        (zerostack-board--insert-session session worktree-path)))
    (when (and (not suppress-load-more) (> (cdr page) limit))
      (zerostack-board--insert-load-more key (cdr page) limit))))

(defun zerostack-board--session-limit-set-p (key)
  "Return non-nil when KEY has an explicit board session limit."
  (and zerostack-board--session-limits
       (gethash (if zerostack--host (cons zerostack--host key) key) zerostack-board--session-limits)))

(defun zerostack-board--session-limit (key)
  "Return currently visible session count for board list KEY."
  (or (and zerostack-board--session-limits
           (gethash (if zerostack--host (cons zerostack--host key) key) zerostack-board--session-limits))
      5))

(defun zerostack-board--set-session-limit (key limit)
  "Set visible session count for board list KEY to LIMIT."
  (unless zerostack-board--session-limits
    (setq-local zerostack-board--session-limits (make-hash-table :test 'equal)))
  (puthash key limit zerostack-board--session-limits))

(defun zerostack-board--insert-load-more (key total shown)
  "Insert a load-more row for session list KEY."
  (let ((remaining (- total shown)))
    (zerostack-board--insert-row
     (format "    + show 5 more (%d remaining)" remaining)
     'zerostack-link-face
     (list :type 'load-more :host zerostack--host
           :key key
           :total total
           :shown shown))))

(defun zerostack-board--insert-load-more-inline (key total shown)
  "Insert an inline load-more button for session list KEY."
  (let* ((remaining (- total shown))
         (start (point))
         (item (list :type 'load-more :host zerostack--host
                     :key key
                     :total total
                     :shown shown)))
    (insert (format "+ show 5 more (%d remaining)" remaining))
    (add-text-properties
     start (point)
     `(face zerostack-link-face
            mouse-face highlight
            help-echo "RET shows more zerostack sessions"
            keymap ,zerostack-board-mode-map
            follow-link t
            zerostack-board-item ,item))))

(defun zerostack-board--session-item (session worktree-path &optional title)
  "Return board item metadata for SESSION under WORKTREE-PATH."
  (list :type 'session :host zerostack--host
        :id (plist-get session :id)
        :title (or title (zerostack-board--one-line (plist-get session :title)))
        :cwd (plist-get session :cwd)
        :worktree-path worktree-path
        :pid (plist-get session :pid)
        :socket (plist-get session :socket)
        :alive (plist-get session :alive)))

(defun zerostack-board--collect-sessions (snapshot)
  "Return all sessions in SNAPSHOT."
  (let (chunks)
    (dolist (project (plist-get (cdr snapshot) :projects))
      (dolist (worktree (plist-get project :worktrees))
        (push (plist-get worktree :sessions) chunks)))
    (dolist (workspace (plist-get (cdr snapshot) :loose-workspaces))
      (push (plist-get workspace :sessions) chunks))
    (apply #'append (nreverse chunks))))

(defun zerostack-board--sessions-and-index ()
  "Return (SESSIONS . SUBAGENT-INDEX) for the current snapshot."
  (let ((snapshot zerostack-board--snapshot))
    (if (and zerostack-board--session-cache
             (eq (car zerostack-board--session-cache) snapshot))
        (cdr zerostack-board--session-cache)
      (let* ((sessions (zerostack-board--collect-sessions snapshot))
             (index (make-hash-table :test 'equal)))
        (dolist (session sessions)
          (when-let* ((parent (plist-get session :parent-session-id)))
            (push session (gethash parent index))))
        (let ((data (cons sessions index)))
          (setq zerostack-board--session-cache (cons snapshot data))
          data)))))

(defun zerostack-board--all-sessions ()
  "Return all sessions in the current board snapshot."
  (car (zerostack-board--sessions-and-index)))

(defun zerostack-board--subagent-children (session-id)
  "Return child subagent sessions for SESSION-ID."
  (reverse (gethash session-id
                    (cdr (zerostack-board--sessions-and-index)))))

(defun zerostack-board--build-chat-buffer-cache ()
  "Build and store the chat-buffer cache for the current render."
  (let ((by-session (make-hash-table :test 'equal))
        (by-socket (make-hash-table :test 'equal)))
    (dolist (buffer (buffer-list))
      (when (zerostack--chat-buffer-p buffer)
        (with-current-buffer buffer
          (when zerostack--session
            (let ((key (cons zerostack--host zerostack--session)))
              (unless (gethash key by-session)
                (puthash key buffer by-session))))
          (when zerostack--socket
            (let ((key (cons zerostack--host
                             (zerostack--normalize-socket zerostack--socket))))
              (unless (gethash key by-socket)
                (puthash key buffer by-socket)))))))
    (let ((cache (cons by-session by-socket)))
      (setq-local zerostack-board--chat-buffer-cache cache)
      cache)))

(defun zerostack-board--chat-buffer (session socket)
  "Return the chat buffer for SESSION or SOCKET on the current host."
  (let ((cache (or zerostack-board--chat-buffer-cache
                   (zerostack-board--build-chat-buffer-cache)))
        (host (or zerostack--host nil)))
    (or (and session
             (gethash (cons host session) (car cache)))
        (and socket
             (gethash (cons host (zerostack--normalize-socket socket))
                      (cdr cache))))))

(defun zerostack-board--insert-session (session &optional worktree-path subdued-session-id indent)
  "Insert one SESSION node."
  (let* ((indent (or indent "    "))
         (alive (plist-get session :alive))
         (title (zerostack-board--one-line (plist-get session :title)))
         (display-title (if (string-empty-p title) "(untitled)" title))
         (buffer (zerostack-board--chat-buffer (plist-get session :id)
                                              (plist-get session :socket)))
         (status (zerostack-board--session-status session buffer))
         (face (if (equal (plist-get session :id) subdued-session-id)
                   'zerostack-board-session-face
                 (zerostack-board--session-face session buffer)))
         (item (zerostack-board--session-item session worktree-path title))
         (children (zerostack-board--subagent-children (plist-get session :id)))
         (sub-key (and children
                       (zerostack-board--fold-key "subagents" zerostack--host
                                                  (plist-get session :id))))
         (sub-mode (and children (zerostack-board--subagent-mode session)))
         (indicator (if children
                        (concat (zerostack-board--fold-glyph sub-mode) " ")
                      "  "))
         (fold-prop (when children
                      (list :key sub-key :kind 'subagents
                            :mode sub-mode :children t)))
         (summary (and children (eq sub-mode 'folded)
                       (zerostack-board--summarize-sessions children "subagent")))
         (start (point)))
    (insert (format "%s%s%s " indent indicator (zerostack-board--alive-marker alive)))
    (let ((title-start (point)))
      (insert display-title)
      (add-text-properties title-start (point) `(face ,face)))
    (insert status)
    (when summary
      (insert "   " (propertize summary 'face 'zerostack-muted-face)))
    (add-text-properties
     start (point)
     `(mouse-face highlight
                  help-echo "RET opens this zerostack board item"
                  keymap ,zerostack-board-mode-map
                  follow-link t
                  zerostack-board-item ,item
                  ,@(when fold-prop `(zerostack-board-fold ,fold-prop))))
    (insert "\n")
    (zerostack-board--insert-subagent-children session worktree-path indent children sub-mode)))

(defun zerostack-board--insert-subagent-children (session _worktree-path indent &optional children mode)
  "Insert child subagent sessions below SESSION."
  (when (null children)
    (setq children (zerostack-board--subagent-children (plist-get session :id))))
  (when (null mode)
    (setq mode (zerostack-board--subagent-mode session)))
  (unless (or (null children) (eq mode 'folded))
    (let* ((key (format "subagents:%s" (plist-get session :id)))
           (expanded (not (eq mode 'auto)))
           (limit (if expanded (zerostack-board--session-limit key) 0))
           (page (zerostack-board--page children #'zerostack-board--keep-visible-p limit))
           (remaining (- (cdr page) limit))
           (child-indent (concat indent "  "))
           (child-forced (zerostack-board--children-forced mode)))
      (let ((zerostack-board--forced-fold child-forced))
        (dolist (child (car page))
          (zerostack-board--insert-session child (plist-get child :cwd) nil child-indent)))
      (when (> remaining 0)
        (zerostack-board--insert-row
         (if expanded
             (format "%s+ show 5 more subagents (%d remaining)" child-indent remaining)
           (format "%s+ show %d subagent%s" child-indent remaining (if (= remaining 1) "" "s")))
         'zerostack-link-face
         (list :type 'load-more :host zerostack--host :key key :total (cdr page) :shown limit))))))

(defun zerostack-board--session-face (session &optional buffer)
  "Return board face for SESSION, considering live BUFFER state."
  (let* ((alive (plist-get session :alive))
         (chat-buffer (or buffer
                          (zerostack-board--chat-buffer (plist-get session :id)
                                                        (plist-get session :socket))))
         (needs-input (and chat-buffer
                           (with-current-buffer chat-buffer
                             (zerostack--needs-input-p))))
         (thinking (and chat-buffer
                        (with-current-buffer chat-buffer zerostack--thinking))))
    (cond
     ((and alive (member (plist-get session :activity) '("waiting-permission" "waiting-input")))
      'zerostack-board-input-face)
     ((and alive (equal (plist-get session :activity) "running"))
      'zerostack-board-thinking-face)
     ((and alive (equal (plist-get session :activity) "idle"))
      'zerostack-board-alive-face)
     (needs-input 'zerostack-board-input-face)
     (thinking 'zerostack-board-thinking-face)
     (alive 'zerostack-board-alive-face)
     (t 'zerostack-board-session-face))))

(defun zerostack-board--insert-row (text face item &optional fold)
  "Insert one board row TEXT with FACE and clickable ITEM metadata."
  (let ((start (point)))
    (insert text)
    (add-text-properties
     start (point)
     `(,@(when face `(face ,face))
       mouse-face highlight
       help-echo "RET opens this zerostack board item"
       keymap ,zerostack-board-mode-map
       follow-link t
       zerostack-board-item ,item
       ,@(when fold `(zerostack-board-fold ,fold))))
    (insert "\n")))

(defun zerostack-board--alive-marker (alive)
  "Return the board marker for ALIVE state."
  (if alive "*" " "))

(defun zerostack-board--session-status (session &optional buffer)
  "Return relative update time, token usage, and subagent state for SESSION."
  (let ((age (zerostack-board--relative-time (or (plist-get session :updated-at) "")))
        (usage (zerostack-board--session-usage session buffer))
        (subagents (unless (plist-get session :subagents-enabled) "subagents off")))
    (format "  %s%s%s%s"
            (if zerostack--host (format "%s  " (or (plist-get session :activity)
                                                    (if (plist-get session :alive) "live" "saved"))) "")
            age
            (if usage (format "  %s" usage) "")
            (if subagents (format "  %s" subagents) ""))))

(defun zerostack-board--session-usage (session buffer)
  "Return context usage text for SESSION, preferring live BUFFER state."
  (let* ((tokens (or (and buffer (with-current-buffer buffer zerostack--tokens))
                     (plist-get session :tokens)))
         (window (or (and buffer (with-current-buffer buffer zerostack--context-window))
                     (plist-get session :context-window))))
    (zerostack--format-token-usage tokens window)))

(defun zerostack--format-token-usage (tokens window)
  "Return token usage for TOKENS and WINDOW."
  (when (and (numberp tokens) (numberp window) (> window 0))
    (format "(%s/%s%%)" (zerostack--format-token-count tokens) (/ (* tokens 100) window))))

(defun zerostack--format-token-count (tokens)
  "Return compact token count string for TOKENS."
  (cond
   ((>= tokens 1000000) (format "%.1fM" (/ tokens 1000000.0)))
   ((>= tokens 1000) (format "%dk" (/ tokens 1000)))
   (t (format "%s" tokens))))

(defun zerostack-board--current-directory-root ()
  "Return the current Projectile/project root, or `default-directory'."
  (zerostack-board--normalize-directory
   (or (and (fboundp 'projectile-project-root)
            (ignore-errors (projectile-project-root)))
       (and (fboundp 'project-current)
            (when-let ((project (project-current nil)))
              (car (project-roots project))))
       default-directory)))

(defun zerostack-board--normalize-directory (directory)
  "Return canonical DIRECTORY without a trailing slash."
  (directory-file-name
   (if (and directory (file-directory-p directory))
       (file-truename directory)
     (expand-file-name (or directory default-directory)))))

(defun zerostack-board--remember-directory (directory)
  "Remember DIRECTORY as an Emacs-side board pin.

Return non-nil when DIRECTORY was newly added."
  (let* ((dir (zerostack-board--normalize-directory directory))
         (existing (mapcar #'zerostack-board--normalize-directory
                           zerostack-board-directories)))
    (unless (member dir existing)
      (setq zerostack-board-directories
            (append zerostack-board-directories (list dir)))
      t)))

(defun zerostack-board--snapshot-has-directory-p (snapshot directory)
  "Return non-nil if SNAPSHOT already contains DIRECTORY."
  (let ((key (zerostack-board--normalize-directory directory))
        (keys (zerostack-board--snapshot-directory-keys snapshot)))
    (gethash key keys)))

(defun zerostack-board--snapshot-directory-keys (snapshot)
  "Return hash table of normalized directories visible in board SNAPSHOT."
  (let ((keys (make-hash-table :test 'equal))
        (projects (plist-get (cdr snapshot) :projects))
        (workspaces (plist-get (cdr snapshot) :loose-workspaces)))
    (cl-labels ((add (path)
                  (when (and (stringp path) (not (string-empty-p path)))
                    (puthash (zerostack-board--normalize-directory path) t keys)))
                (add-session (session)
                  (add (plist-get session :cwd))))
      (dolist (project projects)
        (add (plist-get project :path))
        (dolist (worktree (plist-get project :worktrees))
          (add (plist-get worktree :path))
          (dolist (session (plist-get worktree :sessions))
            (add-session session))))
      (dolist (workspace workspaces)
        (add (plist-get workspace :path))
        (dolist (session (plist-get workspace :sessions))
          (add-session session))))
    keys))

(defun zerostack-board--pinned-workspaces (snapshot)
  "Return pinned workspace plists not already present in SNAPSHOT."
  (when zerostack-board-directories
    (let ((keys (zerostack-board--snapshot-directory-keys snapshot))
          result)
      (dolist (directory zerostack-board-directories)
        (let ((dir (zerostack-board--normalize-directory directory)))
          (unless (gethash dir keys)
            (puthash dir t keys)
            (push (list :path dir
                        :alive nil
                        :updated-at ""
                        :sessions nil
                        :pinned t)
                  result))))
      (nreverse result))))

(defun zerostack-board--one-line (value)
  "Return VALUE as compact one-line text for board rows."
  (let ((text (or value "")))
    (if (string-match-p "[\t\n\r\f\v]\\|  \\|\\`[[:space:]]\\|[[:space:]]\\'" text)
        (string-trim (replace-regexp-in-string "[[:space:]]+" " " text))
      text)))

(defun zerostack-board--path-marker (path)
  "Return a compact directory marker for board PATH."
  (if (and path (not (string-empty-p path)))
      (concat (file-name-nondirectory (directory-file-name path)) "/")
    "-/"))

(defun zerostack-board--relative-time (timestamp)
  "Return a compact relative age for TIMESTAMP."
  (condition-case nil
      (let* ((seconds (max 0 (floor (float-time
                                     (time-subtract (current-time)
                                                    (date-to-time timestamp)))))))
        (cond
         ((< seconds 60) "just now")
         ((< seconds 3600) (format "%dm ago" (/ seconds 60)))
         ((< seconds 86400) (format "%dh ago" (/ seconds 3600)))
         ((< seconds 2592000) (format "%dd ago" (/ seconds 86400)))
         ((< seconds 31536000) (format "%dmo ago" (/ seconds 2592000)))
         (t (format "%dy ago" (/ seconds 31536000)))))
    (error "unknown age")))

(defun zerostack-board--item-at-point (&optional event)
  "Return board item at point or mouse EVENT."
  (when (eventp event)
    (posn-set-point (event-end event)))
  (get-text-property (point) 'zerostack-board-item))

(defun zerostack-board--candidate-label (item line)
  "Return completion label for board ITEM rendered on LINE."
  (let ((type (plist-get item :type)))
    (format "%s%s: %s"
            (if-let* ((host (plist-get item :host))) (format "[%s] " host) "")
            (pcase type
              ('project "project")
              ('worktree "worktree")
              ('workspace "workspace")
              ('session (if (plist-get item :attention) "attention" "session"))
              ('load-more "more")
              (_ (format "%s" type)))
            (string-trim line))))

(defun zerostack-board--candidates (&optional predicate)
  "Return visible board completion candidates matching PREDICATE."
  (let (candidates)
    (save-excursion
      (goto-char (point-min))
      (while (< (point) (point-max))
        (let* ((start (point))
               (end (line-end-position))
               (item (or (get-text-property start 'zerostack-board-item)
                         (and (< start end)
                              (get-text-property (1+ start) 'zerostack-board-item)))))
          (when (and item (or (not predicate) (funcall predicate item)))
            (let* ((line (buffer-substring-no-properties start end))
                   (label (zerostack-board--candidate-label item line)))
              (push (cons label (copy-marker start)) candidates)))
          (forward-line 1))))
    (nreverse candidates)))

(defun zerostack-board--read-candidate (prompt &optional predicate)
  "Read a visible board candidate with PROMPT matching PREDICATE."
  (let ((candidates (zerostack-board--candidates predicate)))
    (unless candidates
      (user-error "No matching zerostack board items"))
    (cdr (assoc (completing-read prompt candidates nil t) candidates))))

(defun zerostack-board-jump ()
  "Jump to a visible zerostack board item using completion."
  (interactive)
  (goto-char (zerostack-board--read-candidate "Jump to: ")))

(defun zerostack-board-open ()
  "Open a visible zerostack board item selected with completion."
  (interactive)
  (goto-char (zerostack-board--read-candidate "Open: "))
  (zerostack-board-open-at-point))

(defun zerostack-board-open-attention ()
  "Dismiss and open a visible Needs attention session selected with completion."
  (interactive)
  (let* ((marker (zerostack-board--read-candidate
                  "Open attention: "
                  (lambda (item)
                    (and (eq (plist-get item :type) 'session)
                         (plist-get item :attention)))))
         (item (save-excursion
                 (goto-char marker)
                 (zerostack-board--item-at-point))))
    (zerostack-board--dismiss-attention item)
    (zerostack-board--open-session item)))

(defun zerostack-board-open-at-point (&optional event)
  "Open the board item at point or mouse EVENT."
  (interactive (list last-nonmenu-event))
  (zerostack-board-open-at-point-for-item (zerostack-board--item-at-point event)))

(defun zerostack-board-open-at-point-for-item (item)
  "Open board ITEM, using its host even for a collapsed child."
  (pcase (plist-get item :type)
    ('machine (zerostack-board-toggle-machine))
    ('category (zerostack-board-toggle))
    ('track (zerostack-board--track-details item))
    ((or 'project 'worktree 'workspace)
     (if-let* ((child (or (plist-get item :workspace-item) (plist-get item :session-item))))
         (zerostack-board-open-at-point-for-item child)
       (dired (zerostack--host-path (plist-get item :host) (plist-get item :path)))))
    ('session (zerostack-board--open-session item))
    ('load-more (zerostack-board--load-more item))
    (_ (message "No zerostack board item at point"))))

(defun zerostack-board--open-session (item)
  "Open SESSION board ITEM."
  (let* ((host (plist-get item :host))
         (cwd (plist-get item :cwd))
         (id (plist-get item :id))
         (default-directory (if (or host cwd)
                                (file-name-as-directory (zerostack--host-path host cwd))
                              default-directory)))
    (if-let* ((socket (plist-get item :socket)))
        (zerostack-connect socket (plist-get item :title) cwd (plist-get item :worktree-path) id)
      (zerostack (list "--session" id) (plist-get item :title) cwd (plist-get item :worktree-path) id))))

(defun zerostack-board--load-more (item)
  "Show five more sessions for load-more ITEM."
  (let ((key (plist-get item :key))
        (shown (or (plist-get item :shown) 0))
        (total (or (plist-get item :total) 0))
        (line (line-number-at-pos))
        (column (current-column)))
    (zerostack-board--set-session-limit
     (if-let* ((host (plist-get item :host))) (cons host key) key)
     (min total (max 5 (+ shown 5))))
    (when zerostack-board--snapshot
      (zerostack-board--render zerostack-board--snapshot)
      (zerostack--goto-line-column line column))))

(defun zerostack-board-create-at-point (&optional event)
  "Create a board child for the project or worktree at point."
  (interactive (list last-nonmenu-event))
  (let ((item (zerostack-board--item-at-point event)))
    (pcase (plist-get item :type)
      ('machine
       (let* ((host (plist-get item :host))
              (base (if host (concat (zerostack--prefix host) "~/") default-directory))
              (path (read-directory-name "Start session in: " base nil t)))
         (zerostack-board--create-session
          (list :host host :path (zerostack--native-path host path)))))
      ('project
       (when (plist-get item :host)
         (user-error "Select a remote worktree or machine to create a session"))
       (zerostack-board--create-worktree item))
      ('worktree
       (zerostack-board--create-session item))
      ('workspace
       (zerostack-board--create-session item))
      (_
       (message "Press c on a project to create a worktree, or a worktree/workspace to create a session")))))

(defun zerostack-board-set-description-at-point (&optional event)
  "Set the Git branch description for the worktree at point."
  (interactive (list last-nonmenu-event))
  (let ((item (zerostack-board--item-at-point event)))
    (pcase (plist-get item :type)
      ('worktree
       (when (plist-get item :host) (user-error "Remote branch editing is not supported"))
       (zerostack-board--set-worktree-description item))
      (_
       (message "Press d on a worktree to set its branch description")))))

(defun zerostack-board--set-worktree-description (worktree)
  "Set branch description for WORKTREE."
  (let ((project-path (plist-get worktree :project-path))
        (branch (plist-get worktree :branch)))
    (unless (and branch (not (string-empty-p branch)) (not (equal branch "detached")))
      (user-error "Worktree has no branch"))
    (let ((description (string-trim (read-string "Branch description: "))))
      (zerostack-board--call-git project-path "config"
                                 (format "branch.%s.description" branch)
                                 description)
      (message "Set branch description for %s" branch)
      (zerostack-board-refresh))))

(defun zerostack-board-stop-at-point (&optional event)
  "Stop the live zerostack session process at point."
  (interactive (list last-nonmenu-event))
  (let ((item (zerostack-board--item-at-point event)))
    (pcase (plist-get item :type)
      ('session
       (if (plist-get item :attention)
           (zerostack-board--dismiss-attention item)
         (zerostack-board--stop-session item)))
      ((or 'worktree 'workspace)
       (if-let ((session (plist-get item :session-item)))
           (zerostack-board--stop-session session)
         (message "Press s on a live session to stop its process")))
      (_
       (message "Press s on a live session to stop its process")))))

(defun zerostack-board-trash-at-point (&optional event)
  "Move the worktree or session at point to trash after confirmation."
  (interactive (list last-nonmenu-event))
  (let ((item (zerostack-board--item-at-point event)))
    (when (plist-get item :host) (user-error "Remote deletion is not supported"))
    (pcase (plist-get item :type)
      ('worktree
       (let ((path (plist-get item :path)))
         (when (yes-or-no-p (format "Move worktree %s to trash? " path))
           (zerostack-board--trash-worktree item))))
      ('session
       (if (plist-get item :attention)
           (zerostack-board--dismiss-attention item)
          (let ((title (or (plist-get item :title) (plist-get item :id))))
            (when (yes-or-no-p (format "Delete session %s and its workspace? " title))
              (zerostack-board--trash-session item)))))
       (_
        (message "Press x on a worktree to trash it or a session to delete it")))))

(defun zerostack-board--stop-session (session)
  "Stop a live SESSION process, close its chat buffer, and refresh the board."
  (let ((pid (plist-get session :pid))
        (title (or (plist-get session :title) (plist-get session :id))))
    (unless (plist-get session :alive)
      (user-error "Session is not alive: %s" title))
    (unless (integerp pid)
      (user-error "Live session has no process id: %s" title))
    (if-let* ((host (plist-get session :host)))
        (when (yes-or-no-p (format "Stop %s on %s? " title host))
          (zerostack-board--remote-action
           host (list "emacs-control" (plist-get session :id) (number-to-string pid))))
      (zerostack-board--stop-local-session session pid title))))

(defun zerostack-board--stop-local-session (session pid title)
  (when (yes-or-no-p (format "Stop zerostack process %s for %s? " pid title))
    (signal-process pid 'term)
    (when-let ((chat-buffer (zerostack--find-chat-buffer (plist-get session :id)
                                                         (plist-get session :socket))))
      (kill-buffer chat-buffer))
    (message "Stopped zerostack process %s" pid)
    (run-at-time 0.2 nil
                 (lambda (buffer)
                   (when (buffer-live-p buffer)
                     (with-current-buffer buffer
                       (zerostack-board-refresh))))
                 (current-buffer))))

(defun zerostack-board--create-worktree (project)
  "Create a git worktree under PROJECT using Emacs-side Git commands."
  (let* ((project-path (expand-file-name (plist-get project :path)))
         (branch (string-trim (read-string "New branch: "))))
    (when (string-empty-p branch)
      (user-error "Branch name is required"))
    (let* ((base (file-name-directory (directory-file-name project-path)))
           (repo-name (file-name-nondirectory (directory-file-name project-path)))
           (dir-name (format "%s_%s" repo-name
                             (zerostack-board--safe-dir-name branch)))
           (default-path (expand-file-name dir-name base))
           (path (expand-file-name
                  (read-file-name "Worktree path: " base default-path nil dir-name)))
           (description (string-trim (read-string "Branch description: ")))
           (common-dir (zerostack-board--git-common-dir project-path))
           (hook (expand-file-name "zerostack/workspace" common-dir)))
      (when (file-regular-p hook)
        (zerostack-board--run-workspace-prepare hook project-path path branch common-dir))
      (zerostack-board--call-git project-path "worktree" "add" "-b" branch path
                                 "origin/HEAD")
      (unless (string-empty-p description)
        (zerostack-board--call-git project-path "config"
                                   (format "branch.%s.description" branch)
                                   description))
      (when (file-regular-p hook)
        (zerostack-board--run-workspace-hydrate hook project-path path branch common-dir))
      (message "Created worktree %s" path)
      (zerostack-board-refresh))))

(defun zerostack-board--git-common-dir (project-path)
  "Return PROJECT-PATH's absolute shared Git directory."
  (let ((path (string-trim
               (zerostack-board--call-git project-path
                                          "rev-parse" "--git-common-dir"))))
    (if (file-name-absolute-p path)
        (expand-file-name path)
      (expand-file-name path project-path))))

(defun zerostack-board--workspace-command-args
    (hook phase project-path path branch common-dir)
  "Return arguments that source HOOK and run workspace hook PHASE."
  (list
   "bash" "-c"
   (concat "set -euo pipefail; "
           "export ZEROSTACK_WORKSPACE_PHASE=\"$2\" "
           "ZEROSTACK_REPO_ROOT=\"$3\" ZEROSTACK_WORKTREE_PATH=\"$4\" "
           "ZEROSTACK_WORKTREE_NAME=\"$5\" ZEROSTACK_GIT_COMMON_DIR=\"$6\"; "
           "source \"$1\"; if declare -F \"$2\" >/dev/null; then \"$2\"; fi")
   "zerostack-workspace" hook phase project-path path branch common-dir))

(defun zerostack-board--workspace-command
    (hook phase project-path path branch common-dir)
  "Return the shell command that sources HOOK and runs PHASE."
  (mapconcat
   #'shell-quote-argument
   (zerostack-board--workspace-command-args
    hook phase project-path path branch common-dir)
   " "))

(defun zerostack-board--run-workspace-prepare (hook project-path path branch common-dir)
  "Synchronously run the workspace prepare function from HOOK."
  (let ((default-directory (file-name-as-directory project-path))
        (command (zerostack-board--workspace-command-args
                  hook "prepare" project-path path branch common-dir)))
    (with-temp-buffer
      (let ((status (apply #'process-file (car command) nil t nil (cdr command))))
        (unless (and (integerp status) (zerop status))
          (user-error "Workspace prepare hook failed: %s"
                      (string-trim (buffer-string))))))))

(defun zerostack-board--run-workspace-hydrate (hook project-path path branch common-dir)
  "Asynchronously run the workspace hydrate function from HOOK."
  (let* ((default-directory (file-name-as-directory path))
         (command (zerostack-board--workspace-command
                   hook "hydrate" project-path path branch common-dir))
         (buffer-name
          (generate-new-buffer-name (format "*zerostack hydrate: %s*" branch))))
    (async-shell-command command buffer-name)
    (with-current-buffer (get-buffer-create buffer-name)
      (let ((inhibit-read-only t))
        (save-excursion
          (goto-char (point-min))
          (insert "$ " command "\n\n"))))))

(defun zerostack-board--main-worktree (path)
  "Return the main worktree associated with the Git checkout at PATH."
  (let ((output (zerostack-board--call-git path "worktree" "list" "--porcelain")))
    (if (string-match "\\`worktree \\(.+\\)$" output)
        (expand-file-name (match-string 1 output))
      (user-error "Cannot determine main worktree from %s" path))))

(defun zerostack-rerun-hydrate ()
  "Rerun the local workspace hydrate hook for the current worktree."
  (interactive)
  (when zerostack--host (user-error "Remote hydration is not supported"))
  (let* ((path (file-truename
                (or zerostack--worktree-dir zerostack--cwd default-directory)))
         (common-dir (zerostack-board--git-common-dir path))
         (hook (expand-file-name "zerostack/workspace" common-dir))
         (project-path (zerostack-board--main-worktree path))
         (branch (string-trim
                  (zerostack-board--call-git path "branch" "--show-current"))))
    (unless (file-regular-p hook)
      (user-error "No workspace hook at %s" hook))
    (when (string-empty-p branch)
      (user-error "Cannot hydrate a detached worktree"))
    (zerostack-board--run-workspace-hydrate
     hook project-path path branch common-dir)))

(defun zerostack-board--create-session (worktree)
  "Start a new zerostack session in WORKTREE."
  (let* ((host (plist-get worktree :host))
         (path (zerostack--host-path host (plist-get worktree :path))))
    (unless (and path (or host (file-directory-p path)))
      (user-error "Worktree does not exist: %s" path))
    (let ((default-directory (file-name-as-directory path)))
      (zerostack nil))))

(defun zerostack-board--trash-worktree (worktree)
  "Move WORKTREE path to trash and prune Git's missing-worktree metadata."
  (let ((path (plist-get worktree :path))
        (project-path (plist-get worktree :project-path)))
    (unless (and path (file-directory-p path))
      (user-error "Worktree does not exist: %s" path))
    (zerostack-board--trash-path path)
    (when (and project-path (file-directory-p project-path))
      (ignore-errors
        (zerostack-board--call-git project-path "worktree" "prune")))
    (message "Moved worktree to trash: %s" path)
    (zerostack-board-refresh)))

(defun zerostack-board--trash-session (session)
  "Delete SESSION and its isolated subagent workspace."
  (let* ((id (plist-get session :id))
         (path (zerostack-board--session-file id)))
    (unless (and path (file-exists-p path))
      (user-error "Session file does not exist: %s" path))
    (zerostack-board--delete-session-id id)
    (message "Deleted session: %s" id)
    (zerostack-board-refresh)))

(defun zerostack-board--delete-session-id (id)
  "Delete session ID and its owned workspace through zerostack."
  (with-temp-buffer
    (let ((status (call-process zerostack-command nil t nil
                                "--emacs-delete-session" id)))
      (unless (zerop status)
        (user-error "Failed to delete session %s: %s"
                    id (string-trim (buffer-string)))))))

(defun zerostack-board--safe-dir-name (value)
  "Return VALUE sanitized for use as a worktree directory name."
  (let ((name (replace-regexp-in-string "[^[:alnum:]_.-]+" "-" value)))
    (if (string-empty-p name) "worktree" name)))

(defun zerostack-board--call-git (dir &rest args)
  "Run git -C DIR ARGS, returning stdout or signaling a user error."
  (with-temp-buffer
    (let ((status (apply #'process-file "git" nil t nil "-C" dir args)))
      (unless (and (integerp status) (zerop status))
        (user-error "git %s failed in %s: %s"
                    (string-join args " ")
                    dir
                    (string-trim (buffer-string))))
      (buffer-string))))

(defun zerostack-board--data-dir ()
  "Return the data directory used by the current Emacs environment."
  (file-name-as-directory
   (or (getenv "ZS_DATA_DIR")
       (expand-file-name "zerostack"
                         (or (getenv "XDG_DATA_HOME")
                             "~/.local/share")))))

(defun zerostack-board--session-file (id)
  "Return the persisted session JSON file path for ID."
  (when id
    (expand-file-name (concat id ".json")
                      (expand-file-name "sessions" (zerostack-board--data-dir)))))

(defun zerostack-board--trash-path (path)
  "Move PATH to the user's trash, or a zerostack trash fallback."
  (if (fboundp 'move-file-to-trash)
      (move-file-to-trash path)
    (let* ((trash-dir (expand-file-name "trash" (zerostack-board--data-dir)))
           (target (zerostack-board--trash-target trash-dir path)))
      (make-directory trash-dir t)
      (rename-file path target))))

(defun zerostack-board--trash-target (trash-dir path)
  "Return a unique fallback trash target under TRASH-DIR for PATH."
  (let* ((base (file-name-nondirectory (directory-file-name path)))
         (stamp (format-time-string "%Y%m%d%H%M%S"))
         (target (expand-file-name (format "%s-%s" base stamp) trash-dir))
         (n 0))
    (while (file-exists-p target)
      (setq n (1+ n))
      (setq target (expand-file-name (format "%s-%s-%d" base stamp n) trash-dir)))
    target))

(defun zerostack--remote-start (args)
  "Launch or replace a daemon and attach only after the remote readiness check."
  (let (request)
    (setq request
          (zerostack--remote-request
           zerostack--host args
           (lambda (output err)
             (when (eq request zerostack--server-process)
               (setq zerostack--server-process nil)
               (condition-case problem
                   (progn
                     (when err (error "%s" err))
                     (let* ((meta (json-parse-string output :object-type 'plist))
                            (id (plist-get meta :session))
                            (socket (plist-get meta :socket)))
                       (unless (and id socket (or (not zerostack--session)
                                                  (string-prefix-p zerostack--session id)))
                         (error "Unexpected session metadata from %s" zerostack--host))
                       (setq zerostack--session id
                             zerostack--pid (plist-get meta :pid)
                             zerostack--remote-log (plist-get meta :log))
                       (unless zerostack--detached-restart
                         (zerostack--delete-current-processes)
                         (zerostack--reset-execution)
                         (zerostack--connect-buffer socket))))
                 (error (zerostack--append-local-line (error-message-string problem) 'zs-error)
                        (message "Remote launch failed: %s" (error-message-string problem))))
               (zerostack-board--refresh-if-visible)
               (when zerostack--detached-restart (kill-buffer (current-buffer)))))
           (directory-file-name zerostack--cwd)))
    (setq zerostack--server-process request)))

(defun zerostack--start-server (args)
  "Start a zerostack server with ARGS in the current buffer."
  (setq zerostack--server-args args)
  (if zerostack--host
      (zerostack--remote-start
       (if (and zerostack--session (equal args (list "--session" zerostack--session)))
           (list "emacs-open" zerostack--session)
         (cons "--emacs-launch" args)))
    (zerostack--start-local-server args)))

(defun zerostack--start-local-server (args)
  (let* ((client-buffer (current-buffer))
         (stderr-buffer (generate-new-buffer " *zerostack stderr*"))
         (command (append (list zerostack-command "--emacs-launch") args))
         (process (make-process
                   :name "zerostack-server"
                   :buffer nil
                   :command command
                   :stderr stderr-buffer
                   :noquery t
                   :sentinel #'zerostack--server-sentinel)))
    (process-put process 'zerostack-startup-deadline (+ (float-time) 35))
    (process-put process 'zerostack-buffer client-buffer)
    (process-put process 'zerostack-stderr-buffer stderr-buffer)
    (setq zerostack--server-process process)
    (setq zerostack--startup-timer
          (run-at-time 0.05 0.05 #'zerostack--poll-server-startup
                       client-buffer stderr-buffer))))

(defun zerostack--poll-server-startup (client-buffer stderr-buffer)
  "Poll STDERR-BUFFER until CLIENT-BUFFER can connect to the printed socket."
  (unless (and (buffer-live-p client-buffer) (buffer-live-p stderr-buffer))
    (when (buffer-live-p client-buffer)
      (with-current-buffer client-buffer
        (when zerostack--startup-timer
          (cancel-timer zerostack--startup-timer)
          (setq zerostack--startup-timer nil)))))
  (when (and (buffer-live-p client-buffer) (buffer-live-p stderr-buffer))
    (let* ((process (buffer-local-value 'zerostack--server-process client-buffer))
           (log-file (and process (process-get process 'zerostack-log-file))))
      (with-current-buffer stderr-buffer
        (when (and process (save-excursion
                             (goto-char (point-min))
                             (re-search-forward "^log \\(.*\\)$" nil t)))
          (setq log-file (match-string 1))
          (process-put process 'zerostack-log-file log-file)))
      (when (and process
                 (> (float-time) (process-get process 'zerostack-startup-deadline)))
        (with-current-buffer client-buffer
          (cancel-timer zerostack--startup-timer)
          (setq zerostack--startup-timer nil)
          (zerostack--append-local-line
           (format "startup timed out; daemon may still be starting. Log: %s" log-file)
           'zs-error)
          (when (bound-and-true-p zerostack--detached-restart)
            (message "Detached restart startup timed out; log: %s" log-file)
            (setq zerostack--detached-restart nil)
            (kill-buffer client-buffer)))))
    (with-current-buffer stderr-buffer
      (when (and (buffer-live-p client-buffer)
                 (save-excursion
                   (goto-char (point-min))
                   (re-search-forward "^socket \\(.*\\)$" nil t)))
        (let ((socket (match-string 1)))
          (with-current-buffer client-buffer
            (when zerostack--startup-timer
              (cancel-timer zerostack--startup-timer)
              (setq zerostack--startup-timer nil))
            (if zerostack--detached-restart
                (progn
                  (setq zerostack--detached-restart nil)
                  (kill-buffer client-buffer))
              (unless (zerostack--connected-to-socket-p socket)
                (zerostack--connect-buffer socket)))))))))

(defun zerostack--server-sentinel (process event)
  "Record zerostack server PROCESS EVENT in its client buffer when possible."
  (let ((buffer (process-get process 'zerostack-buffer))
        (stderr-text (zerostack--server-stderr-text process))
        (terminal (memq (process-status process) '(exit signal closed failed))))
    (if (and terminal (zerop (process-exit-status process)) (buffer-live-p buffer))
        (zerostack--poll-server-startup
         buffer (process-get process 'zerostack-stderr-buffer))
      (when (buffer-live-p buffer)
        (with-current-buffer buffer
          (when (and terminal (eq process zerostack--server-process))
            (when zerostack--startup-timer
              (cancel-timer zerostack--startup-timer)
              (setq zerostack--startup-timer nil))
            (setq zerostack--server-process nil))
          (zerostack--append-local-line
           (if (and (not (zerop (process-exit-status process)))
                    stderr-text
                    (not (string-empty-p stderr-text)))
               (format "server %s: %s" (string-trim event) stderr-text)
             (format "server %s" (string-trim event)))
           (if (zerop (process-exit-status process)) 'zs-muted 'zs-error))
          (when (and terminal (bound-and-true-p zerostack--detached-restart))
            (message "Detached restart server %s: %s" (string-trim event) stderr-text)
            (setq zerostack--detached-restart nil)
            (kill-buffer buffer)))))))

(defun zerostack--server-stderr-text (process)
  "Return user-facing stderr text recorded for server PROCESS."
  (let ((stderr-buffer (process-get process 'zerostack-stderr-buffer)))
    (when (buffer-live-p stderr-buffer)
      (with-current-buffer stderr-buffer
        (let* ((lines (split-string (buffer-string) "\n" t "[[:space:]]+"))
               (visible-lines
                (cl-remove-if
                 (lambda (line)
                   (string-match-p "\\`socket[[:space:]]+" line))
                 lines)))
          (string-join visible-lines "\n"))))))

(defun zerostack-open-server-log ()
  "Show the log of the daemon launched from this buffer."
  (interactive)
  (if-let* ((log-file (if zerostack--host
                          (and zerostack--remote-log
                               (zerostack--host-path zerostack--host zerostack--remote-log))
                        (and zerostack--server-process
                             (process-get zerostack--server-process 'zerostack-log-file)))))
      (find-file-other-window log-file)
    (if-let* ((process zerostack--server-process)
              (buffer (process-get process 'zerostack-stderr-buffer))
              ((buffer-live-p buffer)))
        (pop-to-buffer buffer)
      (user-error "No zerostack server log for this session"))))

(defun zerostack--connect-remote ()
  "Use a raw pipe for the existing session protocol, never a TRAMP shell."
  (let ((default-directory (expand-file-name "~" "/"))
        (err (generate-new-buffer " *zerostack SSH*")))
    (make-process
     :name (concat "zerostack-" zerostack--host) :buffer (current-buffer)
     :command (zerostack--remote-command zerostack--host (list "emacs-proxy" zerostack--session))
     :connection-type 'pipe :coding 'utf-8-unix :noquery t :stderr err
     :filter #'zerostack--process-filter
     :sentinel (lambda (proc event)
                 (when (memq (process-status proc) '(exit signal failed))
                   (unwind-protect
                       (zerostack--process-sentinel
                        proc (concat event (with-current-buffer err (buffer-string))))
                     (kill-buffer err)))))))

(defun zerostack--connect-buffer (socket)
  "Connect the current zerostack buffer to SOCKET."
  (setq zerostack--socket (zerostack--normalize-socket socket))
  (setq zerostack--line-buffer "")
  (let ((proc (if zerostack--host (zerostack--connect-remote)
                (make-network-process
                 :name "zerostack"
                 :buffer (current-buffer)
                 :family 'local
                 :service zerostack--socket
                 :coding 'utf-8-unix
                 :filter #'zerostack--process-filter
                 :sentinel #'zerostack--process-sentinel
                 :noquery t))))
    (when (timerp zerostack--handoff-retry) (cancel-timer zerostack--handoff-retry))
    (setq zerostack--process proc zerostack--handoffs-in-flight nil zerostack--handoff-retry nil)
    (when zerostack--server-process
      (process-put zerostack--server-process 'zerostack-buffer (current-buffer)))
    (zerostack-send-hello)
    (zerostack-attach)))

(defun zerostack--request-metadata ()
  "Request session metadata and activity without a status notice."
  (let ((request (zerostack--next-request)))
    (setq zerostack--metadata-status-request request)
    (zerostack--send-command 'status :request request)))

(defun zerostack--process-sentinel (process event)
  "Record zerostack socket PROCESS EVENT."
  (unless (process-live-p process) (zerostack--login-disconnected process))
  (when (buffer-live-p (process-buffer process))
    (with-current-buffer (process-buffer process)
      (when (and (eq process zerostack--process) (not (process-live-p process)))
        (zerostack--btw-disconnected)
        (zerostack--restore-prompts)
        (zerostack--reset-execution))
      (zerostack--append-local-line
       (format "connection %s" (string-trim event))
       (if (memq (process-status process) '(closed exit signal failed)) 'zs-error 'zs-muted)))))

(defun zerostack--process-filter (process chunk)
  "Handle protocol CHUNK from PROCESS."
  (when (buffer-live-p (process-buffer process))
    (with-current-buffer (process-buffer process)
      (when (eq process zerostack--process)
        (zerostack--consume-chunk chunk)))))

(defun zerostack--consume-chunk (chunk)
  "Consume one raw protocol CHUNK in the current buffer."
  (setq zerostack--line-buffer (concat zerostack--line-buffer chunk))
  (let ((start 0))
    (while (string-match "\n" zerostack--line-buffer start)
      (let ((line (substring zerostack--line-buffer 0 (match-beginning 0))))
        (setq zerostack--line-buffer
              (substring zerostack--line-buffer (match-end 0)))
        (setq start 0)
        (unless (string-empty-p (string-trim line))
          (condition-case err
              (zerostack--handle-form (car (read-from-string line)))
            (error
             (zerostack--append-local-line
              (format "protocol parse error: %s" (error-message-string err))
              'zs-error))))))))

(defun zerostack--send-form (form)
  "Send FORM as one protocol line and return the encoded line."
  (let ((line (concat (let ((print-escape-newlines t))
                        (prin1-to-string form))
                      "\n")))
    (cond
     (zerostack--send-function
      (funcall zerostack--send-function line))
     ((and zerostack--process (process-live-p zerostack--process))
      (process-send-string zerostack--process line))
     (t
      (zerostack--append-local-line "not connected" 'zs-error)))
    line))

(defun zerostack--next-request ()
  "Return the next request id for commands that support one."
  (cl-incf zerostack--request-counter))

(defun zerostack--send-command (name &rest fields)
  "Send command NAME with plist FIELDS."
  (zerostack--send-form (cons name fields)))

(defun zerostack-send-hello ()
  "Send a protocol hello command."
  (interactive)
  (zerostack--send-command 'hello
                           :request (zerostack--next-request)
                           :protocol 1
                           :cols zerostack--cols))

(defcustom zerostack-enable-html t
  "Allow agent-written HTML and JavaScript in a WebKit pane.
Disable for untrusted sessions.  Reattach after changing this setting."
  :type 'boolean)

(defvar-local zerostack--html-rows nil)

(defun zerostack--html-capable-p ()
  (and zerostack-enable-html (display-graphic-p)
       (featurep 'xwidget-internal) (require 'xwidget nil t)
       (fboundp 'make-xwidget)
       (fboundp 'xwidget-webkit-goto-uri)
       (fboundp 'xwidget-webkit-execute-script)))

(defun zerostack--html-data (source)
  (concat "data:text/html;charset=utf-8;base64,"
          (base64-encode-string (encode-coding-string source 'utf-8) t)))

(defvar-local zerostack--html-expanded nil)

(defun zerostack-html-toggle-fullscreen ()
  "Expand an inline document in this window or restore its size."
  (interactive)
  (if zerostack--html-expanded
      (progn
        (apply #'xwidget-resize zerostack--html-expanded)
        (xwidget-webkit-execute-script (car zerostack--html-expanded)
                                       "document.querySelector('iframe').style.maxWidth=''" )
        (setq zerostack--html-expanded nil))
    (let ((widget (or (and (fboundp 'xwidget-at) (xwidget-at (point)))
                      (cadar zerostack--html-rows))))
      (unless widget (user-error "No inline HTML"))
      (setq zerostack--html-expanded (cons widget (xwidget-get widget 'zerostack-size)))
      (xwidget-resize widget (- (window-body-width nil t) (frame-char-width))
                      (- (window-body-height nil t) (frame-char-height)))
      (xwidget-webkit-execute-script widget "document.querySelector('iframe').style.maxWidth='none'"))))

(defun zerostack--face-hex (face attribute fallback)
  "Convert FACE's inherited ATTRIBUTE to a CSS hex color."
  (let* ((name (face-attribute face attribute nil 'default))
         (rgb (and (stringp name) (ignore-errors (color-values name)))))
    (if rgb (apply #'format "#%02x%02x%02x" (mapcar (lambda (c) (/ c 257)) rgb))
      fallback)))

(defun zerostack--html-font (face fallback)
  "Return a CSS font stack for FACE."
  (let ((family (face-attribute face :family nil 'default)))
    (if (and (stringp family) (string-match-p "\\`[[:alnum:] ._-]+\\'" family))
        (format "'%s',%s" family fallback)
      fallback)))

(defun zerostack--html-theme ()
  "Build CSS variables from the current ZeroStack conversation faces."
  (let* ((dark (eq (frame-parameter nil 'background-mode) 'dark))
         (bg (zerostack--face-hex 'zerostack-normal-face :background (if dark "#181818" "#ffffff")))
         (fg (zerostack--face-hex 'zerostack-normal-face :foreground (if dark "#eeeeee" "#202020"))))
    (concat ":root{color-scheme:" (if dark "dark" "light") ";--background:" bg ";--foreground:" fg ";"
            "--font-body:" (zerostack--html-font 'zerostack-normal-face "monospace") ";"
            "--font-mono:" (zerostack--html-font 'zerostack-code-face "monospace") ";"
            "--font-sans:" (zerostack--html-font 'variable-pitch "sans-serif") ";"
            (mapconcat (lambda (pair)
                         (format "--%s:%s;" (car pair) (zerostack--face-hex (cdr pair) :foreground fg)))
                       '((primary . zerostack-link-face) (heading . zerostack-heading-face)
                         (muted-foreground . zerostack-muted-face) (accent . zerostack-tool-face)
                         (destructive . zerostack-error-face) (warning . warning) (success . success)
                         (info . font-lock-constant-face) (string . zerostack-user-face)) "")
            "--radius:6px;--ring:var(--primary);--card-foreground:var(--foreground);
--card:color-mix(in srgb,var(--foreground) 5%,var(--background));
--muted:color-mix(in srgb,var(--foreground) 9%,var(--background));
--border:color-mix(in srgb,var(--foreground) 22%,var(--background));
--code-background:var(--muted);--chart-1:var(--primary);--chart-2:var(--string);
--chart-3:var(--warning);--chart-4:var(--accent);--chart-5:var(--info);--chart-6:var(--destructive)}")))

(defconst zerostack--html-base-css
  "html{background:var(--background);color:var(--foreground);font:14px/1.5 var(--font-body);padding:8px 0}
:where(*),*::before,*::after{box-sizing:border-box}
body{margin:0}
:where(h1,h2,h3,h4,h5,h6){color:var(--heading);line-height:1.25;font-size:1.1em}
:where(body>:first-child){margin-top:0}
:where(a){color:var(--primary)}
:where(code,kbd,pre,samp){font-family:var(--font-mono);background:var(--code-background)}
:where(pre){overflow:auto;padding:8px;border-radius:var(--radius)}
:where(button,input,select,textarea){font:inherit;color:inherit;accent-color:var(--primary)}
:where(button,select,textarea,input:not([type])){background:var(--card);border:1px solid var(--border);border-radius:var(--radius);padding:3px 8px}
:where(:focus-visible){outline:2px solid var(--ring);outline-offset:-2px}
:where(th,td){text-align:start;border-bottom:1px solid var(--border);padding:4px 8px}
:where(img,video){max-width:100%}"
  "Low-specificity defaults for agent HTML. Document styles can override them.")

(defconst zerostack--html-control-script
  "<style>[data-zs-selected]{outline:2px solid var(--ring)!important;outline-offset:-2px!important}</style>
<script>(()=>{
 let current;
 addEventListener('message',event=>{
   if(event.source!==parent || !event.data?.zsControl)return;
   const {zsControl:key,value}=event.data;
   const selector='button,input,select,textarea,details>summary:first-of-type,[tabindex],'+
     '[role=button],[role=checkbox],[role=switch],[role=radio],[role=tab],[role=option],'+
     '[role=menuitem],[role=menuitemcheckbox],[role=menuitemradio],[role=treeitem],'+
     '[role=slider],[role=spinbutton],[role=combobox],[aria-expanded]';
   // Recompute after each action: a disclosure or tab can replace the controls.
   const order=el=>el.tabIndex>0 ? el.tabIndex : Infinity;
   const items=Array.from(document.querySelectorAll(selector))
     .filter(el=>!(el.hasAttribute('tabindex') && el.tabIndex<0) &&
       !el.matches(':disabled,[readonly],input:is([type=hidden],[type=file],[type=password])') &&
       !el.closest('[inert],[hidden],[aria-hidden=true i],[aria-disabled=true i],a[href]') &&
       !el.closest('details:not([open]) > :not(summary:first-of-type)') &&
       el.getClientRects().length && getComputedStyle(el).visibility==='visible')
     .sort((a,b)=>order(a)-order(b));
   if(['first','next','previous','exit'].includes(key)){
     current?.removeAttribute('data-zs-selected');
     const i=items.indexOf(current);
     const backwards=key==='previous';
     const start=backwards ? items.length-1 : 0;
     const index=i<0 || key==='first' ? start : (i+(backwards ? -1 : 1)+items.length)%items.length;
     current=key==='exit' ? null : items[index];
     current?.setAttribute('data-zs-selected','');
     current?.scrollIntoView({block:'nearest',inline:'nearest'});
     return;
   }
   if(!items.includes(current))return;
   const el=current, before=el.value;
   const numeric=el.type==='range'||el.type==='number';
   if(key==='activate'){
     if(typeof el.click==='function')el.click();
     else el.dispatchEvent(new MouseEvent('click',{bubbles:true,cancelable:true}));
     return;
   }
   if(key==='edit'){
     if(numeric && (value.trim()==='' || !Number.isFinite(Number(value))))return;
     if(numeric || el.matches('textarea') || ['text','search','url','email','tel'].includes(el.type))el.value=value;
   }else if(key==='step'){
     if(numeric){
       if(el.step==='any')el.valueAsNumber=(el.valueAsNumber||0)+value;
       else if(value>0)el.stepUp(value);else el.stepDown(-value);
     }else if(el.matches('select')){
       const options=Array.from(el.options).filter(o=>!o.matches(':disabled'));
       const i=options.indexOf(el.selectedOptions[0]);
       const next=options[Math.max(0,Math.min(options.length-1,i+value))];
       if(next)el.selectedIndex=next.index;
     }else{
       const arrow=value<0?'ArrowLeft':'ArrowRight';
       for(const name of ['keydown','keyup'])el.dispatchEvent(new KeyboardEvent(name,
         {key:arrow,code:arrow,shiftKey:Math.abs(value)>1,bubbles:true,cancelable:true}));
       return;
     }
   }
   if(el.value!==before)for(const name of ['input','change'])el.dispatchEvent(new Event(name,{bubbles:true}));
 });
})();</script>"
  "Select HTML controls without taking keyboard focus from Emacs.")

(defvar-local zerostack--html-target nil)

(defun zerostack--html-control (action &optional value)
  "Send ACTION and VALUE to the selected sandboxed document."
  (unless (and zerostack--html-target (xwidget-live-p zerostack--html-target))
    (user-error "No live HTML document"))
  (xwidget-webkit-execute-script
   zerostack--html-target
   (format "frames[0].postMessage(%s,'*')"
           (json-serialize (list :zsControl action :value (or value 0))))))

(defvar zerostack-html-controls-mode-map
  (let ((map (make-sparse-keymap)))
    (dolist (binding '(("TAB" "next") ("<backtab>" "previous")
                       ("<left>" "step" -1) ("<right>" "step" 1)
                       ("S-<left>" "step" -10) ("S-<right>" "step" 10)
                       ("RET" "activate") ("SPC" "activate")))
      (let ((args (cdr binding)))
        (define-key map (kbd (car binding))
                    (lambda () (interactive) (apply #'zerostack--html-control args)))))
    (define-key map (kbd "e") (lambda () (interactive)
                                (zerostack--html-control "edit" (read-string "HTML value: "))))
    (define-key map (kbd "C-g") (lambda () (interactive) (zerostack-html-controls-mode -1)))
    map))

(define-minor-mode zerostack-html-controls-mode
  "Use Emacs keys to control the inline document at point or the latest one."
  :lighter " HTML" :keymap zerostack-html-controls-mode-map
  (if zerostack-html-controls-mode
      (progn
        (setq zerostack--html-target
              (or (and (fboundp 'xwidget-at) (xwidget-at (point)))
                  (cadar zerostack--html-rows)))
        (condition-case err
            (zerostack--html-control "first")
          (error (setq zerostack-html-controls-mode nil zerostack--html-target nil)
                 (user-error "%s" (error-message-string err))))
        (message "HTML: TAB cycle, arrows adjust, e edit, SPC activate, C-g exit"))
    (when (and zerostack--html-target (xwidget-live-p zerostack--html-target))
      (zerostack--html-control "exit"))
    (setq zerostack--html-target nil)))

(defvar zerostack--html-row-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "RET") #'zerostack-html-controls-mode)
    map))

(defun zerostack--html-url (id source &optional delay render cols theme)
  "Keep SOURCE in a separate opaque origin.  Read only its bounded report."
  (unless (or (null delay) (and (integerp delay) (<= 0 delay 5000)))
    (error "Invalid HTML capture delay"))
  (let* ((char-width (frame-char-width))
         (limit (* char-width (or cols zerostack--cols zerostack-default-cols)))
         (theme (or theme (zerostack--html-theme)))
         (policy "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:; base-uri 'none'; form-action 'none'; ")
         (page (concat
                "<!doctype html>" policy "frame-src 'none'\">"
                "<style>" theme zerostack--html-base-css "</style>"
                (when render zerostack--html-control-script)
                "<script>(()=>{
const capture=" (if render "false" "true") ";
const errors=[];
// Request preservation before the first WebGL draw, not after presentation.
const getContext=HTMLCanvasElement.prototype.getContext;
if(capture) HTMLCanvasElement.prototype.getContext=function(type,opts){
 if(type==='webgl'||type==='webgl2'||type==='experimental-webgl')return getContext.call(this,type,{...opts,preserveDrawingBuffer:true});
 return getContext.apply(this,arguments);
};

addEventListener('error',e=>{if(errors.length<5) errors.push(String(e.message).slice(0,200))});
async function snapshot(){
 const w=innerWidth,h=innerHeight;
 const clone=document.documentElement.cloneNode(true);
 // Freeze the copy, not the interactive document.
 const copies=clone.querySelectorAll('*');
 const targets=new Map([[document.documentElement,clone]]);
 document.documentElement.querySelectorAll('*').forEach((el,i)=>targets.set(el,copies[i]));
 for(const a of document.getAnimations?.() || []){
   const src=a.effect?.target,dest=targets.get(src);
   if(!dest || !a.effect.getKeyframes)continue;
   const style=getComputedStyle(src);
   for(const frame of a.effect.getKeyframes())for(const key of Object.keys(frame)){
     if(key in style)dest.style[key]=style[key];
   }
   dest.style.setProperty('animation','none','important');
   dest.style.setProperty('transition','none','important');
 }
 for(const a of document.querySelectorAll('animate,animateTransform,set')){
   const src=a.targetElement,dest=targets.get(src),attr=a.getAttribute('attributeName');
   if(dest && src?.[attr]?.animVal?.valueAsString)dest.setAttribute(attr,src[attr].animVal.valueAsString);
 }
 clone.querySelectorAll('animate,animateTransform,set').forEach(el=>el.remove());

 clone.querySelectorAll('script').forEach(el=>el.remove());
 // In a foreignObject, WebKit does not propagate the body background to the viewport.
 const rootStyle=getComputedStyle(document.documentElement);
 if(rootStyle.backgroundColor==='rgba(0, 0, 0, 0)' && rootStyle.backgroundImage==='none'){
   clone.style.background=getComputedStyle(document.body).background;
   clone.style.display='flow-root';clone.style.overflow='hidden';clone.style.minHeight=h+'px';
   clone.querySelector('body').style.setProperty('background','transparent','important');
 }
 const canvases=document.querySelectorAll('canvas');
 clone.querySelectorAll('canvas').forEach((el,i)=>{
   const src=canvases[i],img=document.createElement('img');
   img.src=src.toDataURL();
   const style=getComputedStyle(src);
   for(const name of style) img.style.setProperty(name,style.getPropertyValue(name));
   img.width=src.clientWidth; img.height=src.clientHeight; el.replaceWith(img);
 });
 const markup=new XMLSerializer().serializeToString(clone);
 const svg=`<svg xmlns='http://www.w3.org/2000/svg' width='${w}' height='${h}'><foreignObject width='100%' height='100%'>${markup}</foreignObject></svg>`;
 const image=new Image();
 image.src='data:image/svg+xml;charset=utf-8,'+encodeURIComponent(svg);
 await image.decode();
 if(canvases.length) await new Promise(resolve=>setTimeout(resolve,100));
 const scale=Math.min(1,1600/w,1200/h);
 const canvas=document.createElement('canvas');
 canvas.width=Math.round(w*scale); canvas.height=Math.round(h*scale);
 const ctx=canvas.getContext('2d');
 ctx.fillStyle=rootStyle.backgroundColor; ctx.fillRect(0,0,canvas.width,canvas.height);
 ctx.drawImage(image,0,0,canvas.width,canvas.height);
 // WebKit can finish decoding the outer SVG before its nested PNGs paint.
 if(canvases.length){
   await new Promise(resolve=>setTimeout(resolve,80));
   ctx.fillRect(0,0,canvas.width,canvas.height);
   ctx.drawImage(image,0,0,canvas.width,canvas.height);
 }
 return canvas.toDataURL('image/png').split(',')[1];
}
addEventListener('load',()=>setTimeout(async ()=>{
 const root=document.documentElement;
 if(!capture){
   // scrollHeight alone never shrinks below the current viewport.
   const measure=()=>parent.postMessage({height:Math.max(root.offsetHeight,
     root.scrollHeight>innerHeight ? root.scrollHeight : 0)},'*');
   const observer=new ResizeObserver(measure);
   observer.observe(root); observer.observe(document.body);
   measure(); parent.postMessage({report:'loaded'},'*'); return;
 }
 const boxes=Array.from(document.querySelectorAll('h1,h2,main,section,button,input,svg,canvas,img')).slice(0,20).map(el=>{
 const {x,y,width,height}=el.getBoundingClientRect();
 return [el.tagName,...[x,y,width,height].map(Math.round)]});
 let png='';
 try { png=await Promise.race([snapshot(),new Promise(resolve=>setTimeout(()=>resolve(''),4000))]) } catch(e){errors.push(String(e))}
 parent.postMessage({png,report:JSON.stringify({viewport:[innerWidth,innerHeight],devicePixelRatio,
 columns:Math.floor(innerWidth/" (number-to-string char-width) "),
 horizontalOverflow:root.scrollWidth>root.clientWidth,
 documentSize:[root.scrollWidth,root.scrollHeight],boxes,errors,
 text:document.body.innerText.slice(0,2000)})},'*');
}," (number-to-string (if render 0 (or delay 650))) "));})();</script>" source)))
    (zerostack--html-data
     (concat "<!doctype html>" policy "frame-src data:\">"
             "<style>" theme "html{background:var(--background)}iframe{position:fixed;top:0;left:0;margin:0;width:100%;max-width:"
             (number-to-string limit) "px;height:100%;border:0}</style>"
             "<script>window.previewId=" (number-to-string id) ";
addEventListener('message',e=>{
 if(e.source!==frames[0])return;
 const h=e.data?.height;
 if(Number.isSafeInteger(h) && h>0 && h<=2147483647)document.title='zs-height:'+h;
 if(typeof e.data?.report==='string'){
 const png=e.data.png;
 window.report=e.data.report.slice(0,6000)+'\\n'+(typeof png==='string' && png.length<=4194304 ? png : '')}});</script>"
             "<iframe sandbox=\"allow-scripts\" src=\"" (zerostack--html-data page) "\"></iframe>"))))

(defvar-local zerostack--html-restore-timer nil)

(defun zerostack--html-schedule-restore (&rest _)
  "Defer WebKit creation until after redisplay and outside the process filter."
  (unless zerostack--html-restore-timer
    (setq zerostack--html-restore-timer
          (run-at-time 0 nil #'zerostack--html-restore-visible (current-buffer)))))

(defvar zerostack--html-title-redisplay (featurep 'neomacs)
  "Non-nil if WebKit title changes request redisplay.")

(defvar-local zerostack--html-size-timer nil)

(defun zerostack--html-stop-sizing ()
  (remove-hook 'pre-redisplay-functions #'zerostack--html-fit-rows t)
  (when zerostack--html-size-timer
    (cancel-timer zerostack--html-size-timer)
    (setq zerostack--html-size-timer nil)))

(defun zerostack--html-fit (widget)
  "Use the cached WebKit title to read height without executing more scripts."
  (when (and (not (eq widget (car zerostack--html-expanded)))
             (xwidget-live-p widget))
    (let ((title (xwidget-webkit-title widget)))
      (when (and (stringp title) (string-match "\\`zs-height:\\([0-9]\\{1,10\\}\\)\\'" title))
        ;; Bound allocations even for hostile documents or viewport-relative CSS.
        (let* ((height (min 4096 (max 1 (string-to-number (match-string 1 title)))))
               (size (xwidget-get widget 'zerostack-size)))
          (unless (= height (cadr size))
            (xwidget-resize widget (car size) height)
            (xwidget-put widget 'zerostack-size (list (car size) height))
            ;; Redisplay may already have laid out the rows below this widget.
            ;; Invalidate that layout after the current pass, not inside it.
            (let ((chat (current-buffer)))
              (run-at-time 0 nil (lambda ()
                                   (when (buffer-live-p chat)
                                     (force-window-update chat)))))))))))

(defun zerostack--html-fit-rows (&optional _window)
  "Apply the latest WebKit heights once per redisplay."
  (save-match-data
    (dolist (row zerostack--html-rows)
      (zerostack--html-fit (cadr row)))))

(defun zerostack--html-track (index widget title &optional restored)
  "Track a new or restored inline widget until the transcript is cleared."
  (push (if restored (list index widget title :restored) (list index widget title))
        zerostack--html-rows)
  ;; Neomacs requests redisplay on TitleChanged.  Other WebKit backends
  ;; may only update the cached title, so retain a timer there.
  (add-hook 'pre-redisplay-functions #'zerostack--html-fit-rows nil t)
  (unless (or zerostack--html-title-redisplay zerostack--html-size-timer)
    (add-hook 'kill-buffer-hook #'zerostack--html-stop-sizing nil t)
    (add-hook 'change-major-mode-hook #'zerostack--html-stop-sizing nil t)
    (let ((chat (current-buffer)))
      (setq zerostack--html-size-timer
            (run-at-time 0.1 0.25
                         (lambda ()
                           (when (get-buffer-window chat t)
                             (with-current-buffer chat
                               (zerostack--html-fit-rows)))))))))

(defun zerostack--html-restore-visible (buffer)
  "Load saved documents in visible rows of BUFFER, once per row."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (setq zerostack--html-restore-timer nil)
      (when (and (get-buffer-window) (zerostack--html-capable-p))
        (dolist (win (get-buffer-window-list buffer))
          (let ((pos (window-start win)) (end (window-end win t)))
            (while (< pos end)
              (let ((next (next-single-property-change pos 'zerostack-html-source nil end)))
                (when-let* ((source (get-text-property pos 'zerostack-html-source))
                            (visible (pos-visible-in-window-p pos win t)))
                  (let ((start (save-excursion (goto-char pos) (line-beginning-position)))
                        (stop (save-excursion (goto-char pos) (line-end-position)))
                        (title (get-text-property pos 'help-echo))
                        (index (get-text-property pos 'zerostack-message-index)))
                    (with-silent-modifications
                      (remove-text-properties start stop '(zerostack-html-source nil))
                      (condition-case err
                          (let* ((cols (or zerostack--cols zerostack-default-cols))
                                 (widget (zerostack--html-create cols title)))
                            (xwidget-webkit-goto-uri widget (zerostack--html-url index source nil t cols))
                            (add-text-properties start stop
                                                 (list 'display (list 'xwidget :xwidget widget)
                                                       'keymap zerostack--html-row-map))
                            (zerostack--html-track index widget title :restored))
                        (error (message "Cannot restore HTML: %s" (error-message-string err)))))))
                (setq pos next)))))))))

(defun zerostack--html-insert (widget title)
  "Insert a client-only row without consuming a server line number."
  (insert (propertize " " 'display (list 'xwidget :xwidget widget)
                      'keymap zerostack--html-row-map
                      'help-echo (or title "HTML")
                      'read-only t 'rear-nonsticky t)
          (propertize "\n" 'read-only t 'rear-nonsticky t)))

(defun zerostack--html-create (cols title)
  "Create a fresh WebKit document without adding it to the transcript."
  (let* ((win (or (get-buffer-window) (selected-window)))
         (cell (frame-char-width (window-frame win)))
         (width (min (* cols cell) (max 1 (- (window-body-width win t) cell))))
         (height (min 360 (max 120 (/ (window-body-height win t) 2))))
         (widget (make-xwidget 'webkit (or title "ZeroStack HTML") width height)))
    (xwidget-put widget 'zerostack-size (list width height))
    (xwidget-put widget 'callback #'ignore)
    widget))

(defun zerostack--html-report (report)
  "Separate JSON diagnostics from the optional base64 PNG in REPORT."
  (let ((separator (string-match "\n" report)))
    (if separator
        (let ((png (substring report (1+ separator))))
          (list (substring report 0 separator) (unless (string-empty-p png) png)))
      (list report))))

(defun zerostack--html-publish (widget title)
  "Insert a completed render after its activity row."
  (zerostack--html-fit widget)
  (zerostack--ensure-prompt)
  (let* ((marker (car (last zerostack--line-markers)))
         (index (and marker (get-text-property marker 'zerostack-message-index)))
         (inhibit-read-only t))
    (zerostack--without-undo
      (save-excursion
        (goto-char zerostack--notice-start-marker)
        (zerostack--html-insert widget title)
        (set-marker zerostack--notice-start-marker (point))))
    (zerostack--html-track index widget title)))

(defun zerostack--html-request (plist)
  (let ((chat (current-buffer)) (proc zerostack--process)
        (source (plist-get plist :html))
        (render (eq (plist-get plist :type) 'html_render))
        (cols (or (plist-get plist :width) zerostack--cols zerostack-default-cols))
        (theme (zerostack--html-theme))
        (title (plist-get plist :title))
        (id (plist-get plist :request)) done timer widget ready-hook)
    (cl-labels
        ((finish (field text &optional png)
           (unless done
             (setq done t)
             (when timer (cancel-timer timer))
             (when (and ready-hook (buffer-live-p chat))
               (with-current-buffer chat
                 (remove-hook 'pre-redisplay-functions ready-hook t)))
             ;; Previews and failed renders are never displayed. Kill their
             ;; WebKit view so it does not keep a process and GPU contexts alive.
             (when (and widget (or (not render) (eq field :error)))
               (ignore-errors (kill-xwidget widget)))
             (when (buffer-live-p chat)
               (with-current-buffer chat
                 (when (eq proc zerostack--process)
                   (apply #'zerostack--send-command 'html-result :request id field text
                          (when png (list :png png)))))))))
      (condition-case err
          (progn
            (unless (zerostack--html-capable-p) (error "WebKit HTML disabled or unavailable"))
            (unless (stringp source) (error "Missing HTML document"))
            (setq widget (zerostack--html-create cols title))
            (let ((tries 0) busy)
              (cl-labels
                  ((check-report ()
                     (unless (or busy done)
                       (setq busy t)
                       (condition-case err
                           (xwidget-webkit-execute-script
                            widget (format "window.previewId===%d && window.report || ''" id)
                            (lambda (report)
                              (setq busy nil)
                              (when (and (not done) (stringp report) (not (string-empty-p report))
                                         (buffer-live-p chat))
                                (with-current-buffer chat
                                  (if render
                                      (progn
                                        (when (eq proc zerostack--process)
                                          (zerostack--html-publish widget title))
                                        (finish :result "Displayed HTML in Emacs"))
                                    (apply #'finish :result (zerostack--html-report report)))))))
                         (error (finish :error (error-message-string err)))))))
                (when (and render zerostack--html-title-redisplay)
                  ;; The first height arrives before publication.  Ask for the
                  ;; normal validated report without waiting for the watchdog.
                  (setq ready-hook
                        (lambda (_window)
                          (when (and (xwidget-live-p widget)
                                     (string-prefix-p "zs-height:" (or (xwidget-webkit-title widget) "")))
                            (remove-hook 'pre-redisplay-functions ready-hook t)
                            (check-report))))
                  (add-hook 'pre-redisplay-functions ready-hook nil t))
                (xwidget-webkit-goto-uri widget (zerostack--html-url id source (plist-get plist :capture-after-ms) render cols theme))
                ;; Previews and hidden buffers cannot rely on redisplay.
                (setq timer (run-at-time 0.25 0.25
                                         (lambda ()
                                           (if (> (cl-incf tries) 48)
                                               (finish :error "WebKit preview timed out")
                                             (check-report))))))))
        (error (finish :error (error-message-string err)))))))

(defun zerostack-attach ()
  "Request a full rendered session snapshot."
  (interactive)
  (apply #'zerostack--send-command 'attach
         :request (zerostack--next-request) :cols zerostack--cols
         :handoffs t (when (zerostack--html-capable-p) '(:html t)))
  (zerostack--request-metadata))

(defun zerostack-render ()
  "Request a full rendered session snapshot via the render alias."
  (interactive)
  (zerostack--send-command 'render
                           :request (zerostack--next-request)
                           :cols zerostack--cols))

(defun zerostack-set-view (cols)
  "Set server render width to COLS."
  (interactive "nColumns: ")
  (setq zerostack--cols (max 20 cols))
  (zerostack--send-command 'set-view
                           :request (zerostack--next-request)
                           :cols zerostack--cols))

(defun zerostack-provider-menu (provider)
  "Switch the current zerostack session to PROVIDER."
  (interactive (list (zerostack--read-provider "Session provider: " zerostack--provider)))
  (zerostack--send-command 'provider
                           :request (zerostack--next-request)
                           :provider provider))

(defun zerostack-model-menu (model)
  "Switch the current zerostack session to MODEL."
  (interactive
   (list (zerostack--read-model zerostack--provider zerostack--model)))
  (zerostack--send-command 'model
                           :request (zerostack--next-request)
                           :model model))

(defun zerostack-subagents-menu (state)
  "Enable or disable subagents for the current zerostack session."
  (interactive (list (completing-read "Subagents: " '("on" "off") nil t)))
  (zerostack--send-command 'subagents
                           :request (zerostack--next-request)
                           :state state))

(defun zerostack-subagent-provider-menu (provider)
  "Switch the current zerostack session's subagent provider to PROVIDER."
  (interactive (list (zerostack--read-provider "Session subagent provider: " zerostack--subagent-provider)))
  (zerostack--send-command 'subagent-provider
                           :request (zerostack--next-request)
                           :provider provider))

(defun zerostack-subagent-models-menu (models)
  "Set permissible MODELS for subagents in the current session."
  (interactive
   (let ((provider (or zerostack--subagent-provider zerostack--provider)))
     (list (zerostack--read-subagent-models provider zerostack--subagent-models))))
  (unless models
    (user-error "At least one subagent model is required"))
  (zerostack--send-command 'subagent-models
                           :request (zerostack--next-request)
                           :models models))

(defun zerostack-list-tools ()
  "List built-in zerostack tools exposed to the current session."
  (interactive)
  (zerostack--send-command 'list-tools :request (zerostack--next-request)))

(defun zerostack-tools ()
  "Alias for `zerostack-list-tools'."
  (interactive)
  (zerostack-list-tools))

(defun zerostack-goal (&optional clear)
  "Show current goal evaluator state. With CLEAR, clear the goal."
  (interactive "P")
  (zerostack--send-command 'goal
                           :request (zerostack--next-request)
                           :action (if clear 'clear 'show)))

(defun zerostack-clear-goal ()
  "Clear the current goal evaluator state."
  (interactive)
  (zerostack-goal t))

(defun zerostack-mcp ()
  "List configured MCP servers and tools."
  (interactive)
  (zerostack--send-command 'mcp :request (zerostack--next-request)))

(defun zerostack--reasoning-effort-supported-p ()
  "Return non-nil when the current model supports OpenAI reasoning effort."
  (and (boundp 'zerostack--reasoning-effort-supported)
       zerostack--reasoning-effort-supported))

(defun zerostack--reasoning-effort-options ()
  "Return server-advertised reasoning efforts, with an old-server fallback."
  (or zerostack--reasoning-efforts '("minimal" "low" "medium" "high")))

(defun zerostack-fast-mode (&optional state)
  "Set Codex Fast mode to STATE: on, off, status, or toggle.
Fast mode uses subscription credits at a higher rate.  A nil STATE toggles."
  (interactive
   (list (completing-read "Codex Fast mode (higher credit use): "
                          '("on" "off" "status") nil t nil nil
                          (if zerostack--fast-mode "off" "on"))))
  (let ((state (or state "toggle")))
    (unless (member state '("on" "off" "status" "toggle"))
      (user-error "Expected fast mode on, off, toggle or status"))
    (zerostack--send-command 'fast :request (zerostack--next-request)
                             :state state)))

(defun zerostack-thinking-menu (&optional level)
  "Set native zerostack thinking/reasoning LEVEL."
  (interactive)
  (let* ((choices (append '("on" "off")
                          (when (zerostack--reasoning-effort-supported-p)
                            (zerostack--reasoning-effort-options))))
         (level (or level
                    (completing-read "Thinking: " choices nil t nil nil zerostack--thinking-level))))
    (zerostack--send-command 'thinking
                             :request (zerostack--next-request)
                             :level level)))

(defvar-local zerostack--question-draft nil)
(defvar-local zerostack--initial-prompt nil)
(defvar-local zerostack--unacknowledged nil
  "Request IDs and input saved until the daemon accepts each prompt.")

(defun zerostack--restore-prompts (&optional request)
  "Recover unacknowledged drafts for REQUEST or a lost connection."
  (let (recovered)
    (dolist (entry zerostack--unacknowledged)
      (when (or (null request) (equal (car entry) request))
        (push (cdr entry) recovered)
        (setq zerostack--unacknowledged (delq entry zerostack--unacknowledged))))
    (when recovered
      (let ((text (string-join recovered "\n")))
        ;; Never put rejected prompts in the answer to an agent question.
        (if zerostack--questions
            (setq zerostack--question-draft
                  (string-join (delq nil (list zerostack--question-draft text)) "\n"))
          (zerostack--insert-input text))))))

(defun zerostack--terminal-resize (frame)
  "Keep the transcript width in sync with the chat windows on FRAME."
  (dolist (win (window-list frame 'no-minibuffer))
    (with-current-buffer (window-buffer win)
      (when (derived-mode-p 'zerostack-mode)
        (let ((width (max 20 (1- (window-body-width win)))))
          (unless (equal width zerostack--cols)
            (if (process-live-p zerostack--process)
                (zerostack-set-view width)
              (setq zerostack--cols width))))))))

(defun zerostack-terminal (executable options)
  "Start an isolated terminal client using EXECUTABLE and parsed OPTIONS.
This entry point is called only by the standalone launcher, never on load."
  (setq zerostack-command executable
        zerostack-default-cols (max 20 (1- (window-body-width)))
        inhibit-startup-screen t
        inhibit-startup-message t
        initial-scratch-message nil
        ring-bell-function #'ignore
        use-short-answers t)
  (menu-bar-mode -1)
  (when (fboundp 'fido-vertical-mode) (fido-vertical-mode 1))
  (zerostack-global-mode 1)
  (add-hook 'window-size-change-functions #'zerostack--terminal-resize)
  (add-hook 'zerostack-mode-hook
            (lambda ()
              (setq-local header-line-format
                          " Zerostack   C-c / commands   C-c z board   C-c C-c abort   C-x C-c detach")))
  (let ((chat (zerostack (plist-get options :args))))
    (switch-to-buffer chat)
    (delete-other-windows)
    (setq zerostack--initial-prompt (plist-get options :prompt))))

(defun zerostack--request (name &rest args)
  (apply #'zerostack--send-command name :request (zerostack--next-request) args))

(defun zerostack-queue (action)
  "List pending prompts, recover the last one as a draft, or clear them."
  (interactive (list (completing-read "Prompt queue: " '("list" "pop" "clear") nil t)))
  (zerostack--request 'queue :action action))

;; Use the existing chat connection, not a second session.  The buffer owns
;; the channel and all of its native renderer, prompt and permission state.
(define-derived-mode zerostack-btw-mode zerostack-mode "Zerostack BTW"
  "Temporary chat sharing the source workspace, but not its transcript."
  (setq-local header-line-format " BTW  ·  Temporary chat  ·  Shared workspace"))
(define-key zerostack-btw-mode-map (kbd "C-c C-c") #'zerostack-btw-cancel)

(defun zerostack--btw-disconnected ()
  "Release this chat's temporary workers, including launches still in flight."
  (when zerostack--btw-source
    (let ((source zerostack--btw-source) (id zerostack--btw-request))
      (setq zerostack--btw-source nil zerostack--btw-request nil
            zerostack--initial-prompt nil zerostack--send-function nil)
      (when (buffer-live-p source)
        (with-current-buffer source
          (setq zerostack--btw-sides (assq-delete-all id zerostack--btw-sides))
          (when (or zerostack--send-function (process-live-p zerostack--process))
            (ignore-errors (zerostack--send-command 'btw-close :target id)))))))
  (let ((sides zerostack--btw-sides))
    (setq zerostack--btw-sides nil)
    (dolist (entry sides)
      (when (buffer-live-p (cdr entry))
        (with-current-buffer (cdr entry)
          (zerostack-disconnect))))))

(defun zerostack--btw-send (line)
  "Send one native protocol LINE on this buffer's private channel."
  (let ((id zerostack--btw-request) (side (current-buffer)))
    (with-current-buffer zerostack--btw-source
      (unless (eq side (alist-get id zerostack--btw-sides))
        (user-error "Side buffer is no longer connected"))
      (zerostack--send-command 'btw-send :target id :line (string-remove-suffix "\n" line)))))

(defun zerostack--btw-reply (plist)
  "Dispatch PLIST only to the requesting buffer, ignoring late replies."
  (when-let* ((id (plist-get plist :request))
              (side (alist-get id zerostack--btw-sides))
              ((buffer-live-p side))
              ;; A plain error can be a launch rejection from an older daemon.
              ;; Once ready, only tagged BTW replies belong to this buffer.
              ((or (plist-member plist :form) (plist-member plist :error)
                   (not (buffer-local-value 'zerostack--send-function side)))))
    (with-current-buffer side
      (let ((form (plist-get plist :form)))
        (cond
         ((eq (car-safe form) 'ready)
          ;; No session identity, second socket, or normal chat deduplication.
          (unless zerostack--send-function
            (setq zerostack--protocol (plist-get (cdr form) :protocol)
                  zerostack--send-function #'zerostack--btw-send)
            (zerostack-attach)))
         (form (zerostack--handle-form form))
         (t
          (let ((reason (or (plist-get plist :error) (plist-get plist :message))))
            (zerostack-disconnect)
            (zerostack--set-status
             (if (or (null reason) (member reason '("missing side question" "reload the Emacs client to open a BTW chat")))
                 "Restart the session daemon for BTW buffer support"
               (format "Side chat failed: %s" reason))))))))
    t))

(defun zerostack-btw (question)
  "Open a temporary native chat for QUESTION without changing this transcript."
  (interactive (list (read-string "Side question: " nil t)))
  (when (derived-mode-p 'zerostack-btw-mode) (user-error "Open BTW from the main chat"))
  (when (string-empty-p (string-trim question)) (user-error "Empty side question"))
  (unless (or zerostack--send-function (process-live-p zerostack--process))
    (user-error "Not connected"))
  (let ((source (current-buffer)) (id (zerostack--next-request))
        (host zerostack--host) (cols zerostack--cols)
        (side (generate-new-buffer (format "*zerostack: BTW: %s*"
                                           (or zerostack--session-title zerostack--session "session")))))
    (with-current-buffer side
      (zerostack-btw-mode)
      (setq zerostack--host host zerostack--cols cols
            zerostack--btw-source source zerostack--btw-request id
            zerostack--initial-prompt (substring-no-properties question))
      ;; Show the question without waiting for the first round trip.
      ;; The normal attach and user-render replace this provisional line.
      (zerostack--replace-lines 0 (list (list :face 'zs-user :text zerostack--initial-prompt)))
      (zerostack--set-status "Starting side chat…"))
    (push (cons id side) zerostack--btw-sides)
    (display-buffer side)
    (when (eq side (alist-get id zerostack--btw-sides))
      (condition-case err
          (zerostack--send-command 'btw :request id :buffer t)
        (error (zerostack--btw-reply (list :request id :message (error-message-string err))))))
    side))

(defun zerostack-btw-cancel ()
  "Interrupt this side chat or the most recent active one from its source."
  (interactive)
  (let ((side (if (derived-mode-p 'zerostack-btw-mode) (current-buffer)
                (cl-loop for (_ . buffer) in zerostack--btw-sides
                         when (and (buffer-live-p buffer)
                                   (with-current-buffer buffer
                                     (or zerostack--initial-prompt (zerostack--execution-active-p))))
                         return buffer))))
    (unless side (user-error "No side question running"))
    (with-current-buffer side
      (if zerostack--initial-prompt
          (progn (zerostack-disconnect) (zerostack--set-status "Cancelled"))
        (zerostack-abort)))))

(defun zerostack-security-mode (mode)
  "Set session permission MODE."
  (interactive (list (completing-read "Permission mode: "
                                      '("standard" "guarded" "readonly" "planwrite" "restrictive" "yolo") nil t)))
  (when (or (not (equal mode "yolo")) (yes-or-no-p "Allow operations outside the workspace too? "))
    (zerostack--request 'mode :mode mode)))

(defun zerostack-rename (title)
  "Rename the saved session to TITLE."
  (interactive (list (read-string "Session name: " zerostack--session-title)))
  (zerostack--request 'rename :name title))

(defun zerostack-clear ()
  "Clear conversation history without changing any files in the workspace."
  (interactive)
  (when (yes-or-no-p "Clear this conversation, including its summaries? ")
    (zerostack--request 'clear)))

(defun zerostack-undo-turn ()
  "Remove the last turn from the conversation.  Files are not changed."
  (interactive)
  (zerostack--request 'undo))

(defun zerostack-history ()
  "Choose a previous prompt on the session host for editing."
  (interactive)
  (zerostack--request 'history))

(defun zerostack-retry ()
  "Recall the last prompt as a draft."
  (interactive)
  (zerostack--request 'retry))

(defun zerostack--choose-history (buffer history)
  ;; Never enter a recursive minibuffer from a process filter.
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (if (null history) (message "No prompt history")
        (zerostack--insert-input (completing-read "Recall prompt: " history nil t nil
                                                  (and zerostack--btw-source t)))))))

(defun zerostack-shell-command (command)
  "Run COMMAND in the session workspace.  Save the result in the chat."
  (interactive (list (read-shell-command "Run in session and record output: ")))
  (zerostack--request 'shell-command :command command))

(defun zerostack-drop-file (index)
  "Remove the attachment at zero-based INDEX."
  (interactive "nAttachment index: ")
  (zerostack--request 'file-drop :index index))

(defun zerostack--file-completion ()
  "Offer file completion after @ in editable input."
  (when (and (markerp zerostack--input-marker) (>= (point) zerostack--input-marker))
    (save-restriction
      (narrow-to-region zerostack--input-marker (point))
      (when (looking-back "\\(?:^\\|[[:space:]]\\)@\\([^[:space:]]*\\)" (point-min))
        (list (match-beginning 1) (point) #'completion-file-name-table :exclusive 'no)))))

;; The board has a short-lived, login-only process.  A chat borrows its
;; existing connection, so even project-local servers use the live config.
(defvar-local zerostack--login-id nil)
(defvar-local zerostack--login-target nil)
(defvar-local zerostack--login-stage nil)
(defvar-local zerostack--login-timer nil)
(defvar-local zerostack--login-listener nil)
(defvar-local zerostack--login-clients nil)

(define-derived-mode zerostack-login-mode special-mode "Zerostack login"
  "Sign in on a Zerostack host.  Use RET on a button; q cancels and closes."
  (buffer-disable-undo)
  (add-hook 'change-major-mode-hook #'zerostack--login-cleanup nil t)
  (add-hook 'kill-buffer-hook #'zerostack--login-cleanup nil t))
(define-key zerostack-login-mode-map (kbd "q") #'kill-current-buffer)

(defun zerostack--login-close-listener ()
  (when zerostack--login-listener (delete-process zerostack--login-listener))
  (setq zerostack--login-listener nil)
  (dolist (client zerostack--login-clients)
    (when (process-live-p client) (delete-process client)))
  (setq zerostack--login-clients nil))

(defun zerostack--login-cleanup (&optional finished)
  (when (timerp zerostack--login-timer) (cancel-timer zerostack--login-timer))
  (zerostack--login-close-listener)
  (when (and zerostack--process
             (eq (process-get zerostack--process 'login-buffer) (current-buffer)))
    (process-put zerostack--process 'login-buffer nil)
    (when (process-live-p zerostack--process)
      (cond ((eq (process-buffer zerostack--process) (current-buffer))
             (delete-process zerostack--process))
            ((and zerostack--login-target (not finished))
             (ignore-errors (zerostack--send-command 'login-cancel :request zerostack--login-id))))))
  (setq zerostack--process nil zerostack--login-stage nil))

(defun zerostack--login-heading ()
  (erase-buffer)
  (insert (propertize (format "Login on %s" (or zerostack--host "this machine"))
                      'face 'zerostack-heading-face))
  (when zerostack--login-target
    (insert (if (eq (car zerostack--login-target) :server) "  ·  MCP: " "  ·  ")
            (cadr zerostack--login-target)))
  (insert "\n\n"))

(defun zerostack--login-finish (text &optional finished)
  "Remove the URL and device code, including on failure."
  (zerostack--login-cleanup finished)
  (let ((inhibit-read-only t))
    (zerostack--login-heading)
    (insert text "\n\nq  Close\n")
    (goto-char (point-min)))
  (message "Zerostack login (%s): %s" (or zerostack--host "Local") text))

(defun zerostack--login-disconnected (process)
  (when-let* ((buffer (process-get process 'login-buffer)) ((buffer-live-p buffer)))
    (with-current-buffer buffer
      (zerostack--login-finish "Disconnected before login was confirmed. Check the host and retry."))))

(defun zerostack--login-wait (stage seconds)
  (when (timerp zerostack--login-timer) (cancel-timer zerostack--login-timer))
  (let ((buffer (current-buffer)))
    (setq zerostack--login-stage stage
          zerostack--login-timer
          (run-at-time seconds nil
                       (lambda ()
                         (when (buffer-live-p buffer)
                           (with-current-buffer buffer
                             (when (eq stage zerostack--login-stage)
                               (zerostack--login-finish "Login timed out. Please try again.")))))))))

(defun zerostack--login-start (target)
  (setq zerostack--login-target target)
  (zerostack--login-wait (if target 'starting 'listing) 120)
  (let ((inhibit-read-only t))
    (zerostack--login-heading)
    (insert (if target "Starting authorization…" "Loading login options…") "\n\nq  Cancel\n"))
  (apply #'zerostack--send-command 'login :request zerostack--login-id target))

(defun zerostack--login-button (label target)
  (insert-text-button label 'follow-link t 'action (lambda (_) (zerostack--login-start target)))
  (insert "\n"))

(defun zerostack--login-choices (servers)
  (zerostack--login-wait 'choosing 300)
  (let ((inhibit-read-only t))
    (zerostack--login-heading)
    (insert "Model providers\n")
    (let ((start (point)))
      (zerostack--login-button "ChatGPT Codex" '(:provider "openai-codex"))
      (zerostack--login-button "OpenCode Go" '(:provider "opencode-go"))
      (insert "\nMCP servers\n")
      (unless servers (insert "No OAuth servers configured.\n"))
      (dolist (name servers)
        (zerostack--login-button name (list :server name)))
      (insert "\nRET  Sign in     TAB  Next     q  Cancel\n")
      (goto-char start))))

(defun zerostack--login-callback-p (line state)
  "Only relay a GET for this login.  Rust checks state and issuer again."
  (let ((case-fold-search nil))
    (and (string-match "\\`GET /callback\\?\\([!-~]+\\) HTTP/1\\.[01]\\'" line)
         (let ((query (url-parse-query-string (match-string 1 line))))
           (and (equal (cdr (assoc "state" query)) (list state))
                (or (assoc "code" query) (assoc "error" query)))))))

(defun zerostack--login-http (client chunk state)
  "Accept a bounded, possibly fragmented HTTP request line, never headers."
  (let* ((input (concat (process-get client 'input) chunk))
         (end (string-match "\r?\n" input)))
    (cond
     ((> (or end (length input)) 8192) (delete-process client))
     ((not end) (process-put client 'input input))
     (t
      (let* ((line (substring input 0 end))
             (valid (and (eq zerostack--login-stage 'callback)
                         (ignore-errors (zerostack--login-callback-p line state)))))
        (ignore-errors
          (process-send-string
           client (concat (if valid "HTTP/1.1 200 OK" "HTTP/1.1 400 Bad Request")
                          "\r\nConnection: close\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\n\r\n"
                          (if valid "Return to Emacs for the login result." "Invalid callback."))))
        (delete-process client)
        (when valid
          (zerostack--login-close-listener)
          (zerostack--login-wait 'exchanging 120)
          (let ((inhibit-read-only t))
            (zerostack--login-heading)
            (insert "Checking authorization…\n"))
          (zerostack--send-command 'login-callback :request zerostack--login-id :line line)))))))

(defun zerostack--login-listen (url port)
  "Bind only the browser machine's loopback address, never an SSH -L port."
  (let* ((query (and (string-match "?\\([^#]+\\)" url)
                     (url-parse-query-string (match-string 1 url))))
         (state (cadr (assoc "state" query)))
         (buffer (current-buffer)))
    (unless (and (integerp port) (<= 1024 port 65535) (stringp state) (not (string-empty-p state))
                 (equal (cdr (assoc "state" query)) (list state))
                 (equal (cdr (assoc "redirect_uri" query))
                        (list (format "http://127.0.0.1:%s/callback" port))))
      (error "Invalid OAuth callback address or state"))
    (setq zerostack--login-listener
          (make-network-process
           :name "zerostack-oauth" :server t :family 'ipv4 :host "127.0.0.1"
           :service port :coding 'binary :noquery t
           :log (lambda (_ client _event)
                  (if (or (not (buffer-live-p buffer))
                          (>= (length (buffer-local-value 'zerostack--login-clients buffer)) 8))
                      (delete-process client)
                    (with-current-buffer buffer (push client zerostack--login-clients))
                    (run-at-time 5 nil (lambda () (when (process-live-p client) (delete-process client))))))
           :sentinel (lambda (client _event)
                       (when (and (buffer-live-p buffer) (not (process-live-p client)))
                         (with-current-buffer buffer
                           (setq zerostack--login-clients (delq client zerostack--login-clients)))))
           :filter (lambda (client chunk)
                     (when (buffer-live-p buffer)
                       (with-current-buffer buffer (zerostack--login-http client chunk state))))))))

(defun zerostack--login-open-url (url)
  (let ((default-directory (expand-file-name "~" "/")))
    (condition-case nil (browse-url url)
      (error (message "Browser unavailable. Copy the link from the login buffer.")))))

(defun zerostack--login-challenge (plist)
  (let* ((url (plist-get plist :url)) (code (plist-get plist :code))
         (provider (plist-get zerostack--login-target :provider))
         (case-fold-search nil) (inhibit-read-only t))
    ;; Provider verification sites are fixed. An MCP endpoint can be supplied
    ;; by a project: show the origin and require an explicit click or RET.
    (unless (and (stringp url) (string-match "\\`https?://\\([^/?#@[:space:]]+\\)/" url)
                 (not (string-match-p "[[:space:][:cntrl:]\\\\]" url)))
      (error "Unsafe authorization URL"))
    (let ((origin (match-string 1 url)))
      (if provider
          (progn
            (unless (and (stringp code) (string-match-p "\\`[[:alnum:]_-]+\\'" code)
                         (pcase provider
                           ("openai-codex" (equal url "https://auth.openai.com/codex/device"))
                           ("opencode-go" (string-prefix-p "https://opencode.ai/" url))))
              (error "Unexpected device verification website or code"))
            (zerostack--login-wait 'device (* 31 60)))
        (let ((port (plist-get plist :port)))
          (condition-case nil (zerostack--login-listen url port)
            (file-error (error "Cannot listen on 127.0.0.1:%s. Check the local port and try again" port))))
        (zerostack--login-wait 'callback 300))
      (zerostack--login-heading)
      (when provider (insert "Device code:  " (propertize code 'face 'bold) "\n\n"))
      (let ((start (point)))
        (insert-text-button (concat "Open " origin " in your browser") 'follow-link t
                            'action (lambda (_) (zerostack--login-open-url url)))
        (insert "\n\n" (if provider "Approve the code in your browser."
                        "Press RET to authorize. Check the website before approving.")
                "\n\n" url "\n\nq  Cancel\n")
        (goto-char start))
      (when provider (zerostack--login-open-url url)))))

(defun zerostack--login-reply (plist)
  "Consume only replies for an explicit request on this exact connection."
  (when-let* ((proc zerostack--process) ((processp proc))
              (buffer (process-get proc 'login-buffer)) ((buffer-live-p buffer)))
    (with-current-buffer buffer
      (when (and (eq proc zerostack--process) (equal (plist-get plist :request) zerostack--login-id))
        (condition-case err
            (cond
             ((or (plist-get plist :error) (plist-get plist :message))
              (let ((reason (or (plist-get plist :error) (plist-get plist :message))))
                (zerostack--login-finish
                 (if (equal reason "unknown command 'login'")
                     "Restart this older daemon or sign in from the board." reason) t)))
             ((and (eq zerostack--login-stage 'listing) (plist-member plist :servers))
              (zerostack--login-choices (plist-get plist :servers)))
             ((and (eq zerostack--login-stage 'starting) (plist-get plist :url))
              (zerostack--login-challenge plist))
             ((and (memq zerostack--login-stage '(device exchanging)) (plist-get plist :done))
              (zerostack--login-finish
               (format "Signed in. Credentials saved on %s." (or zerostack--host "this machine")) t)))
          (error (zerostack--login-finish (error-message-string err))))
        t))))

(defun zerostack--login-worker (host)
  (let ((args '("emacs-login")) (errors (generate-new-buffer " *zerostack login diagnostics*")))
    (condition-case err
        (make-process
         :name "zerostack-login" :buffer (current-buffer) :stderr errors
         :command (if host (zerostack--remote-command host args) (cons zerostack-command args))
         :connection-type 'pipe :coding 'utf-8-unix :noquery t
         :filter #'zerostack--process-filter
         :sentinel (lambda (proc _event)
                     (unless (process-live-p proc)
                       (zerostack--login-disconnected proc)
                       (when (buffer-live-p errors) (kill-buffer errors)))))
      (error (kill-buffer errors) (signal (car err) (cdr err))))))

(defun zerostack--login-host ()
  (cond
   ((derived-mode-p 'zerostack-mode) zerostack--host)
   ((derived-mode-p 'zerostack-board-mode)
    (when zerostack-board--machines
      (let* ((hosts (mapcar #'zerostack-machine-host zerostack-board--machines))
             (default (get-text-property (point) 'zerostack-machine))
             (choice (completing-read "Login host: " (cons "(local)" hosts) nil t nil nil
                                      (if (member default hosts) default "(local)"))))
        (unless (equal choice "(local)") choice))))
   (t (user-error "Open a Zerostack session or the board to log in"))))

;;;###autoload
(defun zerostack-login (&optional target)
  "Log in on this session's host or choose a host on the board."
  (interactive)
  (let* ((host (zerostack--login-host)) (id (zerostack--next-request))
         (chat (derived-mode-p 'zerostack-mode)) (proc (and chat zerostack--process))
         (existing (and proc (process-get proc 'login-buffer)))
         (default-directory (expand-file-name "~" "/")))
    (when (and chat (not (process-live-p proc))) (user-error "Session is disconnected"))
    (if (buffer-live-p existing) (pop-to-buffer existing)
      (let ((buffer (generate-new-buffer (format "*Zerostack login: %s*" (or host "Local")))))
        (with-current-buffer buffer
          (zerostack-login-mode)
          (setq zerostack--login-id id zerostack--host host)
          (condition-case err
              (progn
                (setq zerostack--process (or proc (zerostack--login-worker host)))
                (process-put zerostack--process 'login-buffer buffer)
                (zerostack--login-start target))
            (error (kill-buffer buffer) (signal (car err) (cdr err)))))
        (pop-to-buffer buffer)))))

(defun zerostack-mcp-login (name)
  "Start OAuth for MCP server NAME on this session's host."
  (interactive "sMCP server: ")
  (zerostack-login (list :server name)))

(defun zerostack-mcp-logout (name)
  "Forget the OAuth token for MCP server NAME."
  (interactive "sMCP server: ")
  (when (yes-or-no-p (format "Remove stored token for %s? " name))
    (zerostack--request 'mcp-logout :server name)))

(defun zerostack-save-model (name)
  "Save the current provider and model as quick model NAME."
  (interactive "sQuick model name: ")
  (when zerostack--host (user-error "Use the remote host's config command"))
  (message "%s" (zerostack--config-command "save-model" name zerostack--provider zerostack--model)))

(defun zerostack-refresh-models ()
  "Refresh the current provider's model catalog."
  (interactive)
  (when zerostack--host (user-error "Use the remote host's config command"))
  (let ((models (zerostack--config-lines "models" zerostack--provider "--refresh")))
    (zerostack-model-menu (completing-read "Model: " models nil nil nil nil zerostack--model))))

(defun zerostack--show-report (title body)
  (let ((buffer (get-buffer-create (format "*Zerostack %s: %s*" title zerostack--session))))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert body "\n")
        (goto-char (point-min))
        (special-mode)))
    (display-buffer buffer)))

(defun zerostack--worktree-pair ()
  (when zerostack--host (user-error "Use Git on the remote host"))
  (let* ((here (file-truename default-directory))
         (root (string-trim (zerostack-board--call-git here "rev-parse" "--show-toplevel")))
         (main (zerostack-board--main-worktree here)))
    (when (file-equal-p main root) (user-error "Already in the main worktree"))
    (list root main)))

(defun zerostack-worktree-exit ()
  "Open a session in the main worktree.  Leave this one intact."
  (interactive)
  (let ((default-directory (file-name-as-directory (cadr (zerostack--worktree-pair)))))
    (zerostack)))

(defun zerostack-worktree-merge ()
  "Explicitly merge committed work into the main checkout.  Never push or delete."
  (interactive)
  (pcase-let* ((`(,root ,main) (zerostack--worktree-pair))
               (branch (string-trim (zerostack-board--call-git root "branch" "--show-current")))
               (target (string-trim (zerostack-board--call-git main "branch" "--show-current"))))
    (when (or (string-empty-p branch) (string-empty-p target)) (user-error "Detached HEAD"))
    (dolist (dir (list root main))
      (unless (string-empty-p (zerostack-board--call-git dir "status" "--porcelain"))
        (user-error "Commit or stash changes in %s first" dir)))
    (when (yes-or-no-p (format "Merge %s into %s in %s? " branch target main))
      (condition-case err
          (message "%s" (zerostack-board--call-git main "merge" "--no-edit" "--" branch))
        (user-error
         (let ((files (zerostack-board--call-git main "diff" "--name-only" "--diff-filter=U")))
           (if (string-empty-p files) (signal (car err) (cdr err))
             (zerostack--show-report "Merge conflicts" files)
             (if (yes-or-no-p (format "Abort this merge? No leaves conflicts in %s for resolution. " main))
                 (zerostack-board--call-git main "merge" "--abort")
               (let ((default-directory (file-name-as-directory main))) (vc-dir main))))))))))

(defun zerostack-send-prompt (text)
  "Submit TEXT, or queue it after the active prompt."
  (interactive "sPrompt: ")
  (unless (or zerostack--send-function (process-live-p zerostack--process))
    (user-error "Not connected; input retained"))
  (let ((request (zerostack--next-request)))
    (zerostack--send-command 'prompt :request request :text text :queue t)
    (push (cons request text) zerostack--unacknowledged)
    (zerostack--set-thinking t)))

(defun zerostack--message-index-at-point ()
  "Return rendered zerostack message index at point."
  (get-text-property (point) 'zerostack-message-index))

(defvar-local zerostack--fork-files nil
  "Draft media paths to attach after a fork daemon connects.")

(defun zerostack-fork (&optional index)
  "Fork the conversation in the same directory, before user message INDEX.
With no INDEX, copy the full retained conversation.  With a prefix argument,
use the user message at point, or ask for an index.  Open a separate buffer
and daemon.  Leave the original session unchanged."
  (interactive (list (when current-prefix-arg
                       (or (zerostack--message-index-at-point)
                           (read-number "Fork before user message index: ")))))
  (unless (or (null index) (and (integerp index) (>= index 0)))
    (user-error "Fork index must be a nonnegative integer"))
  (apply #'zerostack--send-command 'fork
         (append (list :request (zerostack--next-request))
                 (when index (list :index index)))))

(defun zerostack-rewind (&optional index)
  "Rewind the current session to before message INDEX and load it for editing."
  (interactive)
  (let* ((index (or index
                    (and (use-region-p)
                         (save-excursion
                           (goto-char (region-beginning))
                           (zerostack--message-index-at-point)))
                    (zerostack--message-index-at-point)
                    (read-number "Rewind to user message index: ")))
         (request (zerostack--next-request)))
    (unless (yes-or-no-p (format "Rewind to before message %s? " index))
      (user-error "Rewind cancelled"))
    (zerostack--set-status (format "rewinding to message %s" index))
    (zerostack--send-command 'rewind :request request :index index)))

(defun zerostack-redo ()
  "Restore the last rewind or undo."
  (interactive)
  (zerostack--send-command 'redo :request (zerostack--next-request)))

(defun zerostack-compact (&optional instructions)
  "Compact the current zerostack session, optionally using INSTRUCTIONS."
  (interactive "sCompaction instructions (optional): ")
  (let ((request (zerostack--next-request))
        (instructions (and instructions (string-trim instructions))))
    (zerostack--set-status "compacting...")
    (zerostack--set-thinking t)
    (if (and instructions (not (string-empty-p instructions)))
        (zerostack--send-command 'compact
                                 :request request
                                 :instructions instructions)
      (zerostack--send-command 'compact :request request))))

(defun zerostack-loop ()
  "Start a loop, or stop the active loop in the current zerostack session."
  (interactive)
  (if zerostack--loop-active
      (when (yes-or-no-p "Stop active zerostack loop? ")
        (zerostack-loop-stop))
    (let* ((prompt (string-trim (read-string "Loop prompt: ")))
           (max-text (string-trim (read-string "Max iterations (empty for unlimited): ")))
           (run (string-trim (read-string "Validation command (optional): ")))
           (max (unless (string-empty-p max-text)
                  (string-to-number max-text))))
      (when (string-empty-p prompt)
        (user-error "Loop prompt is required"))
      (zerostack-loop-start prompt max run))))

(defun zerostack-loop-start (prompt &optional max run plan)
  "Start a native loop with PROMPT and optional MAX/RUN/PLAN settings."
  (interactive "sLoop prompt: ")
  (let ((request (zerostack--next-request))
        (fields (list :request nil :prompt prompt)))
    (setq fields (plist-put fields :request request))
    (when (and max (numberp max) (> max 0))
      (setq fields (plist-put fields :max max)))
    (when (and run (not (string-empty-p (string-trim run))))
      (setq fields (plist-put fields :run (string-trim run))))
    (when (and plan (not (string-empty-p (string-trim plan))))
      (setq fields (plist-put fields :plan (string-trim plan))))
    (zerostack--set-thinking t)
    (zerostack--set-status "starting loop")
    (apply #'zerostack--send-command 'loop-start fields)))

(defun zerostack-loop-stop ()
  "Stop the native loop and abort the active loop iteration if needed."
  (interactive)
  (setq zerostack--loop-active nil
        zerostack--loop-label nil)
  (zerostack--clear-pending-permissions)
  (zerostack--set-thinking nil)
  (zerostack--set-status "stopping loop")
  (zerostack--send-command 'loop-stop :request (zerostack--next-request)))

(defun zerostack-loop-status ()
  "Request native loop status."
  (interactive)
  (zerostack--send-command 'loop-status :request (zerostack--next-request)))

(defun zerostack-abort ()
  "Abort the active zerostack turn."
  (interactive)
  (zerostack--clear-pending-permissions)
  (zerostack--set-thinking nil)
  (zerostack--set-status nil)
  (zerostack--send-command 'abort :request (zerostack--next-request)))

(defun zerostack-request-sessions (&optional limit)
  "Request live zerostack sessions from the connected server.

LIMIT defaults to 50."
  (interactive "P")
  (zerostack--send-command 'list-sessions
                           :request (zerostack--next-request)
                           :limit (or (and limit (prefix-numeric-value limit)) 50)))

(defun zerostack-request-status ()
  "Request current session status."
  (interactive)
  (zerostack--send-command 'status :request (zerostack--next-request)))

(defun zerostack-timing ()
  "Show command and text-generation block wait times for the current session."
  (interactive)
  (zerostack--send-command 'timing :request (zerostack--next-request)))

(defun zerostack-attachment-menu ()
  "Choose an attachment action for the current zerostack session."
  (interactive)
  (let* ((choices '("path" "clipboard" "list" "drop" "drop all"))
         (choice (completing-read "Attach: " choices nil t)))
    (pcase choice
      ("path" (call-interactively #'zerostack-add-file))
      ("clipboard" (zerostack-add-clipboard))
      ("list" (zerostack-list-files))
      ("drop" (call-interactively #'zerostack-drop-file))
      ("drop all" (zerostack-drop-all-files)))))

(defun zerostack-add-file (path)
  "Attach file at PATH to the current zerostack session."
  (interactive (list (read-file-name "Attach file: " nil nil t)))
  (zerostack--send-command 'file-add
                           :request (zerostack--next-request)
                           :path (if zerostack--host
                                     (zerostack--native-path zerostack--host (expand-file-name path))
                                   (expand-file-name path))))

(defun zerostack-yank ()
  "Yank text, or attach image/media clipboard contents."
  (interactive)
  (unless (zerostack-add-clipboard t)
    (call-interactively #'yank)))

(defun zerostack--copy-image-file (path mime)
  "Copy local image PATH to the clipboard with type MIME."
  (or (and (getenv "WAYLAND_DISPLAY") (executable-find "wl-copy")
           (equal 0 (call-process "wl-copy" path nil nil "--type" mime)))
      (and (getenv "DISPLAY") (executable-find "xclip")
           (equal 0 (call-process "xclip" path nil nil
                                  "-selection" "clipboard" "-t" mime "-i")))))

(defun zerostack-copy-image ()
  "Copy the original file for the inline image at or just before point."
  (interactive)
  (let ((image (get-char-property (point) 'display)))
    ;; Emacs can place point just after an image when clicking it.
    (when (and (not (eq (car-safe image) 'image)) (> (point) (point-min)))
      (setq image (get-char-property (1- (point)) 'display)))
    (unless (eq (car-safe image) 'image)
      (user-error "No inline image at point"))
    (let* ((path (plist-get (cdr image) :file))
           (mime (alist-get (plist-get (cdr image) :type)
                            '((png . "image/png") (jpeg . "image/jpeg")
                              (gif . "image/gif") (webp . "image/webp")
                              (svg . "image/svg+xml") (tiff . "image/tiff")
                              (bmp . "image/bmp")))))
      (unless (and path mime)
        (user-error "This inline image has no supported source file"))
      (unless (and (not (file-remote-p path)) (file-regular-p path)
                   (file-readable-p path))
        (user-error "Image file is not readable"))
      (unless (zerostack--copy-image-file path mime)
        (user-error "Cannot copy image: check wl-copy on Wayland or xclip on X11"))
      (message "Image copied to clipboard"))))

(defun zerostack-add-clipboard (&optional quiet)
  "Attach image data from the clipboard to the current zerostack session.

When QUIET is non-nil, return nil instead of raising an error when no image
clipboard content is available."
  (interactive)
  (when (and zerostack--host (not quiet))
    (user-error "Attach an image on %s instead" zerostack--host))
  (let ((path (unless zerostack--host (zerostack--clipboard-image-file))))
    (unless path
      (unless quiet
        (zerostack--set-notice "clipboard: no image found")
        (user-error "Clipboard does not contain image data")))
    (when path
      (zerostack--set-status (format "attaching clipboard: %s"
                                     (file-name-nondirectory path)))
      (zerostack-add-file path))
    path))

(defun zerostack--try-yank-media ()
  "Try Emacs' native `yank-media' clipboard path.

Return non-nil when a registered media handler attached something."
  (when (and (not zerostack--host) (fboundp 'yank-media))
    (let ((before zerostack--request-counter))
      (condition-case nil
          (progn
            (yank-media)
            (> zerostack--request-counter before))
        (error nil)))))

(defun zerostack--yank-media-image (type data)
  "Attach pasted image DATA of MIME TYPE using `yank-media'."
  (let* ((mime (if (symbolp type) (symbol-name type) (format "%s" type)))
         (extension (zerostack--image-extension mime))
         (path (zerostack--write-clipboard-temp-file
                (string-as-unibyte data)
                extension
                t)))
    (zerostack--set-status (format "attaching pasted image: %s" mime))
    (zerostack-add-file path)))

(defun zerostack--image-extension (mime)
  "Return a file extension for image MIME."
  (pcase (downcase (or mime ""))
    ("image/jpeg" "jpg")
    ("image/jpg" "jpg")
    ("image/png" "png")
    ("image/gif" "gif")
    ("image/webp" "webp")
    (_
     (or (car (split-string (or (cadr (split-string (or mime "") "/")) "")
                            "[;+]" t))
         "img"))))

(defun zerostack-list-files ()
  "List files/media queued in the current zerostack session."
  (interactive)
  (zerostack--send-command 'file-list :request (zerostack--next-request)))

(defun zerostack-drop-all-files ()
  "Drop all files/media queued in the current zerostack session."
  (interactive)
  (when (yes-or-no-p "Drop all attached files/media? ")
    (zerostack--send-command 'file-drop-all :request (zerostack--next-request))))



(defun zerostack--clipboard-text ()
  "Return text currently available from the clipboard or kill ring."
  (or (catch 'text
        (dolist (target (zerostack--clipboard-text-targets))
          (when-let ((text (zerostack--clipboard-selection target)))
            (when (and (stringp text) (not (string-empty-p text)))
              (throw 'text text)))))
      (zerostack--clipboard-text-from-command)
      (ignore-errors (current-kill 0 t))))

(defun zerostack--clipboard-text-from-command ()
  "Return text from common platform clipboard commands."
  (catch 'text
    (dolist (command '(("wl-paste" "--no-newline")
                       ("xclip" "-selection" "clipboard" "-o")
                       ("pbpaste")))
      (when-let ((text (apply #'zerostack--clipboard-command-output nil command)))
        (unless (string-empty-p text)
          (throw 'text text))))))

(defun zerostack--clipboard-selection (target)
  "Return CLIPBOARD selection TARGET, ignoring unsupported targets."
  (when (fboundp 'gui-get-selection)
    (ignore-errors
      (gui-get-selection 'CLIPBOARD
                         (if (symbolp target) target (intern target))))))


(defun zerostack--clipboard-text-targets ()
  "Return GUI clipboard target symbols commonly used for text."
  (append (mapcar #'intern '("text/plain;charset=utf-8" "text/plain"))
          '(UTF8_STRING STRING TEXT COMPOUND_TEXT)))


(defun zerostack--clipboard-image-file ()
  "Write clipboard image data to a temporary file and return its path, if any."
  (or (zerostack--clipboard-image-from-selection)
      (zerostack--clipboard-image-from-command)))

(defun zerostack--clipboard-image-from-selection ()
  "Read image data directly from the GUI clipboard selection."
  (catch 'path
    (dolist (spec '(("image/png" . "png")
                    ("image/jpeg" . "jpg")
                    ("image/gif" . "gif")
                    ("image/webp" . "webp")))
      (let ((data (zerostack--clipboard-selection (car spec))))
        (when (and (stringp data) (> (length data) 0))
          (throw 'path
                 (zerostack--write-clipboard-temp-file
                  (string-as-unibyte data)
                  (cdr spec)
                  t)))))))

(defun zerostack--clipboard-image-from-command ()
  "Read image data from common platform clipboard commands."
  (catch 'path
    (dolist (cmd '(("wl-paste" "png" "--type" "image/png" "--no-newline")
                   ("wl-paste" "jpg" "--type" "image/jpeg" "--no-newline")
                   ("wl-paste" "gif" "--type" "image/gif" "--no-newline")
                   ("wl-paste" "webp" "--type" "image/webp" "--no-newline")
                   ("xclip" "png" "-selection" "clipboard" "-t" "image/png" "-o")
                   ("xclip" "jpg" "-selection" "clipboard" "-t" "image/jpeg" "-o")
                   ("xclip" "gif" "-selection" "clipboard" "-t" "image/gif" "-o")
                   ("xclip" "webp" "-selection" "clipboard" "-t" "image/webp" "-o")))
      (let ((program (car cmd))
            (ext (cadr cmd))
            (args (cddr cmd)))
        (when-let ((data (apply #'zerostack--clipboard-command-output t program args)))
          (throw 'path
                 (zerostack--write-clipboard-temp-file data ext t)))))
    (when (executable-find "pngpaste")
      (let ((path (make-temp-file "zerostack-clipboard-" nil ".png")))
        (when (eq (process-file "pngpaste" nil nil nil path) 0)
          (push path zerostack--clipboard-temp-files)
          path)))))

(defun zerostack--clipboard-command-output (binary program &rest args)
  "Return PROGRAM ARGS clipboard output or nil.

When BINARY is non-nil, preserve unibyte data."
  (when (executable-find program)
    (with-temp-buffer
      (when binary
        (set-buffer-multibyte nil))
      (let ((coding-system-for-read (if binary 'binary 'utf-8-unix))
            (coding-system-for-write (if binary 'binary 'utf-8-unix)))
        (when (eq (apply #'process-file program nil t nil args) 0)
          (let ((text (buffer-string)))
            (unless (string-empty-p text)
              text)))))))


(defun zerostack--write-clipboard-temp-file (data extension binary)
  "Write clipboard DATA to a temp file with EXTENSION.

When BINARY is non-nil, DATA is written with binary coding."
  (let ((path (make-temp-file "zerostack-clipboard-" nil (concat "." extension))))
    (with-temp-buffer
      (when binary
        (set-buffer-multibyte nil))
      (insert data)
      (let ((coding-system-for-write (if binary 'binary 'utf-8-unix)))
        (write-region (point-min) (point-max) path nil 'silent)))
    (push path zerostack--clipboard-temp-files)
    path))

(defun zerostack--cleanup-clipboard-temp-files ()
  "Remove temporary files created from clipboard attachments."
  (dolist (path zerostack--clipboard-temp-files)
    (ignore-errors
      (when (file-exists-p path)
        (delete-file path))))
  (setq zerostack--clipboard-temp-files nil))

(defun zerostack-permission-answer (request decision &optional pattern)
  "Answer permission REQUEST with DECISION and optional allow-always PATTERN."
  (interactive
   (list (read-number "Permission request: ")
         (intern (completing-read "Decision: " '("allow-once" "allow-always" "deny") nil t))
         nil))
  ;; The protocol currently uses :request for the permission id itself.
  (if (and pattern (not (string-empty-p (string-trim pattern))))
      (zerostack--send-command 'permission-answer
                               :request request
                               :decision decision
                               :pattern pattern)
    (zerostack--send-command 'permission-answer
                             :request request
                             :decision decision)))

(defun zerostack-insert-newline ()
  "Insert a newline into the current prompt input."
  (interactive)
  (zerostack--ensure-prompt)
  (let ((inhibit-read-only t))
    (goto-char (max (marker-position zerostack--input-marker)
                    (min (point) (marker-position zerostack--controls-start-marker))))
    (insert "\n")))

(defvar-local zerostack--questions nil)
(defvar-local zerostack--choice nil)

(defun zerostack--question-options ()
  (plist-get (car zerostack--questions) :options))

(defun zerostack--question-send (answer)
  "Send ANSWER for the current question.  Nil cancels it."
  (unless zerostack--questions (user-error "No pending question"))
  (let ((id (plist-get (car zerostack--questions) :request)))
    (if answer
        (progn
          (when (string-blank-p answer) (user-error "Choose an option or type an answer"))
          (zerostack--send-command 'question-answer :request id :decision 'answer :text answer))
      (zerostack--send-command 'question-answer :request id :decision 'cancel))))

(defun zerostack-question-cancel ()
  "Cancel the question, not the turn."
  (interactive)
  (zerostack--question-send nil))

(defun zerostack-question-complete ()
  "Read a choice or a custom answer in the minibuffer."
  (interactive)
  (let* ((question (car zerostack--questions))
         (answer (completing-read (concat (plist-get question :question) " ")
                                  (zerostack--question-options))))
    (when (eq question (car zerostack--questions))
      (zerostack--question-send answer))))

(defun zerostack--choose (index)
  (setq zerostack--choice index)
  (zerostack--refresh-prompt)
  (goto-char zerostack--controls-start-marker))

(defun zerostack-question-next (&optional backwards)
  "Select the next option, or the previous one if BACKWARDS."
  (interactive)
  (let ((count (length (zerostack--question-options))))
    (when (> count 0)
      (zerostack--choose (mod (+ (or zerostack--choice (if backwards 0 -1))
                                 (if backwards -1 1)) count)))))

(defun zerostack-question-digit ()
  "Select a numbered option only in an empty answer field."
  (interactive)
  (let ((index (- last-command-event ?1)))
    (if (and (= (point) zerostack--input-marker zerostack--controls-start-marker)
             (nth index (zerostack--question-options)))
        (zerostack--choose index)
      (self-insert-command 1))))

(define-minor-mode zerostack-question-mode
  "Answer a pending agent question in the session buffer."
  :lighter " ? Awaiting input"
  :keymap (let ((map (make-sparse-keymap)))
            (dotimes (i 9) (define-key map (vector (+ ?1 i)) #'zerostack-question-digit))
            (define-key map (kbd "TAB") #'zerostack-question-next)
            (define-key map (kbd "<backtab>") (lambda () (interactive) (zerostack-question-next t)))
            (define-key map (kbd "C-g") (lambda () (interactive) (zerostack--choose nil)))
            (define-key map (kbd "C-c C-c") #'zerostack-send-input)
            (define-key map (kbd "C-c C-k") #'zerostack-question-cancel)
            (define-key map (kbd "C-c C-i") #'zerostack-question-complete)
            map))

(defun zerostack--set-questions (questions)
  "Show one of QUESTIONS at a time.  Preserve the original prompt draft."
  (unless (eq (car questions) (car zerostack--questions))
    (zerostack--ensure-prompt)
    (unless zerostack--questions
      (setq zerostack--question-draft
            (buffer-substring-no-properties zerostack--input-marker zerostack--controls-start-marker)))
    (zerostack--clear-input)
    (setq zerostack--choice nil zerostack--questions questions)
    (zerostack-question-mode (if questions 1 -1))
    (zerostack--refresh-prompt)
    (unless questions
      (zerostack--insert-input zerostack--question-draft)
      (setq zerostack--question-draft nil)))
  (setq zerostack--questions questions)
  (zerostack-board--refresh-if-visible))

(defun zerostack--insert-question ()
  (let ((start (point)) (question (car zerostack--questions)))
    (insert (propertize "\n?  " 'face 'zerostack-prompt-face)
            (propertize (plist-get question :question) 'face 'bold) "\n")
    (cl-loop for answer in (zerostack--question-options) for i from 0 do
             (let ((value answer))
               (insert "   ")
               (insert-text-button (format "[%d] %s" (1+ i) value)
                                   'face (if (eq i zerostack--choice) 'highlight 'zerostack-link-face)
                                   'follow-link t 'action (lambda (_) (zerostack--question-send value)))
               (insert "\n")))
    (insert "   ")
    (insert-text-button "[Other answer]" 'follow-link t 'action (lambda (_) (zerostack-question-complete)))
    (insert "  ")
    (insert-text-button "[Cancel]" 'follow-link t 'action (lambda (_) (zerostack-question-cancel)))
    (insert "\n\n")
    (add-text-properties start (point) '(read-only t rear-nonsticky t))))

(defun zerostack-send-input ()
  "Send the current input line as a normal zerostack prompt."
  (interactive)
  (zerostack--ensure-prompt)
  (let ((text (string-trim-right
               (buffer-substring-no-properties
                (marker-position zerostack--input-marker)
                (marker-position zerostack--controls-start-marker)))))
    (cond
     (zerostack--questions
      (zerostack--question-send
       (if (and (string-empty-p text) zerostack--choice)
           (nth zerostack--choice (zerostack--question-options)) text)))
     ((string-empty-p text)
      (zerostack--append-local-line "empty input" 'zs-muted))
     (t
      (zerostack-send-prompt text)
      (zerostack--clear-input)))))

(when (featurep 'hydra)
  (defhydra zerostack-command-hydra (:hint nil :color blue)
    "
^Session^       ^Agent^          ^Models^                ^System^
^───────^       ^─────^          ^──────^                ^──────^
_w_ rewind      _l_ loop         _p_ provider            _T_ tools
_u_ redo        _t_ thinking     _m_ model               _M_ MCP
_c_ compact     _i_ timing       _e_ subagents           _v_ view
_g_ goal        _k_ skill        _P_ subagent provider   _h_ hydrate
_G_ clear goal  _a_ attach       _S_ subagent models     _L_ log
_o_ artifact    _f_ fast mode                             _R_ restart
_F_ fork        _/_ all commands                          _b_ login
"
    ("k" zerostack-skill-menu)
    ("a" zerostack-attachment-menu)
    ("c" zerostack-compact)
    ("w" zerostack-rewind)
    ("F" zerostack-fork)
    ("u" zerostack-redo)
    ("g" zerostack-goal)
    ("/" zerostack--command-menu-fallback)
    ("G" zerostack-clear-goal)
    ("l" zerostack-loop)
    ("h" zerostack-rerun-hydrate)
    ("t" zerostack-thinking-menu)
    ("f" zerostack-fast-mode)
    ("i" zerostack-timing)
    ("p" zerostack-provider-menu)
    ("m" zerostack-model-menu)
    ("e" zerostack-subagents-menu)
    ("P" zerostack-subagent-provider-menu)
    ("S" zerostack-subagent-models-menu)
    ("T" zerostack-list-tools)
    ("M" zerostack-mcp)
    ("b" zerostack-login)
    ("v" zerostack-set-view)
    ("o" zerostack-open-last-artifact)
    ("L" zerostack-open-server-log)
    ("R" zerostack-restart-daemon)))

(defun zerostack-command-menu ()
  "Open the zerostack command menu."
  (interactive)
  (if (fboundp 'zerostack-command-hydra/body)
      (zerostack-command-hydra/body)
    (zerostack--command-menu-fallback)))

(defconst zerostack--commands
  '(("skill" . zerostack-skill-menu)
    ("attach" . zerostack-attachment-menu)
    ("compact" . zerostack-compact)
    ("fork" . zerostack-fork)
    ("rewind" . zerostack-rewind)
    ("redo" . zerostack-redo)
    ("loop" . zerostack-loop)
    ("thinking" . zerostack-thinking-menu)
    ("fast" . zerostack-fast-mode)
    ("timing" . zerostack-timing)
    ("provider" . zerostack-provider-menu)
    ("model" . zerostack-model-menu)
    ("subagents" . zerostack-subagents-menu)
    ("subagent-provider" . zerostack-subagent-provider-menu)
    ("subagent-model" . zerostack-subagent-models-menu)
    ("goal" . zerostack-goal)
    ("clear-goal" . zerostack-clear-goal)
    ("hydrate" . zerostack-rerun-hydrate)
    ("tools" . zerostack-list-tools)
    ("mcp" . zerostack-mcp)
    ("view" . zerostack-set-view)
    ("artifact" . zerostack-open-last-artifact)
    ("log" . zerostack-open-server-log)
    ("restart" . zerostack-restart-daemon)
    ("queue" . zerostack-queue)
    ("btw" . zerostack-btw)
    ("cancel-btw" . zerostack-btw-cancel)
    ("mode" . zerostack-security-mode)
    ("permission" . zerostack-permission-menu)
    ("undo" . zerostack-undo-turn)
    ("history" . zerostack-history)
    ("retry" . zerostack-retry)
    ("rename" . zerostack-rename)
    ("clear" . zerostack-clear)
    ("shell" . zerostack-shell-command)
    ("save-model" . zerostack-save-model)
    ("refresh-models" . zerostack-refresh-models)
    ("login" . zerostack-login)
    ("mcp-login" . zerostack-mcp-login)
    ("mcp-logout" . zerostack-mcp-logout)
    ("worktree-merge" . zerostack-worktree-merge)
    ("worktree-exit" . zerostack-worktree-exit)
    ("board" . zerostack-board-add-current-directory)
    ("disconnect" . zerostack-disconnect)))

(defun zerostack--command-menu-fallback ()
  "Choose from all session commands using standard completion."
  (interactive)
  (let ((choice (completing-read "Zerostack command: " (mapcar #'car zerostack--commands) nil t)))
    (call-interactively (cdr (assoc choice zerostack--commands)))))

(defun zerostack-permission-menu ()
  "Select and answer a pending permission request."
  (interactive)
  (let ((requests nil))
    (maphash
     (lambda (request plist)
       (push (cons (format "%s  %s" request (or (plist-get plist :tool) "tool"))
                   request)
             requests))
     zerostack--pending-permissions)
    (if (null requests)
        (zerostack--set-notice "no pending permissions")
      (let* ((label (completing-read "Permission: " (mapcar #'car requests) nil t))
             (request (cdr (assoc label requests)))
             (decision (completing-read "Decision: " '("allow-once" "allow-always" "deny") nil t))
             (pattern (when (equal decision "allow-always")
                        (read-string "Allow-always pattern: "))))
        (zerostack-permission-answer request (intern decision) pattern)))))

(defun zerostack-skill-menu ()
  "Select a discovered skill and insert a skill directive at the prompt."
  (interactive)
  (let ((skills (zerostack--discover-skills)))
    (when (null skills)
      (zerostack--update-session-metadata-from-board)
      (setq skills (zerostack--discover-skills)))
    (if (null skills)
        (zerostack--set-notice "no skills discovered")
      (let* ((labels (mapcar (lambda (skill)
                               (cons (format "%s — %s"
                                             (plist-get skill :name)
                                             (plist-get skill :description))
                                     skill))
                             skills))
             (label (completing-read "Skill: " (mapcar #'car labels) nil t))
             (skill (cdr (assoc label labels))))
        (zerostack--insert-input
         (format "Use the %s skill at %s. "
                 (plist-get skill :name)
                 (file-local-name (plist-get skill :path))))
        (zerostack--set-notice (format "selected skill: %s" (plist-get skill :name)))))))

(defun zerostack--update-session-metadata-from-board ()
  "Refresh chat metadata from a board snapshot when status has not arrived yet."
  (when (and (not zerostack--host) (or zerostack--session zerostack--socket))
    (when-let* ((match (ignore-errors (zerostack--find-session-in-board (zerostack-board--fetch)))))
      (let ((session (plist-get match :session))
            (worktree (plist-get match :worktree)))
        (zerostack--set-session-metadata (plist-get session :title)
                                         (plist-get session :cwd)
                                         (plist-get worktree :path))
        t))))

(defun zerostack--find-session-in-board (snapshot)
  "Return board match plist for this chat session in SNAPSHOT."
  (let ((projects (plist-get (cdr snapshot) :projects))
        found)
    (dolist (project projects found)
      (dolist (worktree (plist-get project :worktrees))
        (dolist (session (plist-get worktree :sessions))
          (when (and (not found)
                     (zerostack--board-session-matches-chat-p session))
            (setq found (list :project project
                              :worktree worktree
                              :session session))))))))

(defun zerostack--board-session-matches-chat-p (session)
  "Return non-nil when board SESSION describes the current chat buffer."
  (or (and zerostack--session
           (equal (plist-get session :id) zerostack--session))
      (and zerostack--socket
           (equal (plist-get session :socket) zerostack--socket))))

(defun zerostack--execution-active-p ()
  (or zerostack--thinking zerostack--loop-active (zerostack--needs-input-p)))

(defun zerostack--reset-execution ()
  "Discard transient daemon state without announcing a completed turn."
  (when zerostack--ready-notify-timer
    (cancel-timer zerostack--ready-notify-timer))
  (setq zerostack--ready-notify-timer nil
        zerostack--thinking nil
        zerostack--loop-active nil
        zerostack--loop-label nil
        zerostack--status nil)
  (zerostack--clear-pending-permissions))

(defvar zerostack--restarting-idle nil)

(defun zerostack-restart-daemon ()
  "Restart this buffer's zerostack daemon without closing the buffer."
  (interactive)
  (when (derived-mode-p 'zerostack-btw-mode)
    (user-error "Temporary side chats cannot be restarted"))
  (when (zerostack--startup-active-p)
    (user-error "Wait for daemon startup before restarting"))
  (let ((args (if zerostack--session
                  (list "--session" zerostack--session)
                zerostack--server-args))
        (pid zerostack--pid))
    (when (and (process-live-p zerostack--process) (not pid))
      (user-error "Attached daemon has not reported its process id yet"))
    (when (and (zerostack--execution-active-p)
               (not (yes-or-no-p "Restart will interrupt the current turn. Restart anyway? ")))
      (user-error "Restart cancelled"))
    (if zerostack--host
        (progn
          (unless (and zerostack--session (integerp pid) (> pid 1))
            (user-error "Reconnect to the remote daemon before restarting"))
          (zerostack--remote-start
           (append (list "emacs-control" zerostack--session (number-to-string pid) "--restart")
                   (when (or zerostack--restarting-idle (not (zerostack--execution-active-p)))
                     '("--idle-only")))))
      (zerostack--restart-local args pid))))

(defun zerostack--restart-local (args pid)
  (when pid
    (unless (and (integerp pid) (> pid 1)
                 zerostack--socket
                 (equal (string-trim
                         (let ((pid-file (expand-file-name
                                          "pid" (file-name-directory zerostack--socket))))
                           (with-temp-buffer
                             (insert-file-contents pid-file)
                             (buffer-string))))
                        (number-to-string pid)))
      (user-error "Cannot verify attached zerostack daemon identity"))
    (unless (zerop (signal-process pid 'term))
      (user-error "Could not stop attached zerostack daemon %s" pid)))
  (zerostack--delete-current-processes)
  (zerostack--reset-execution)
  (setq zerostack--line-buffer "")
  (zerostack--append-local-line "restarting zerostack --emacs" 'zs-muted)
  (zerostack--restart-after-exit args pid (+ (float-time) 5)))

(defun zerostack--restart-after-exit (args pid deadline)
  "Start with ARGS after PID exits, waiting no longer than DEADLINE."
  (setq zerostack--startup-timer nil)
  (cond
   ((and pid (process-attributes pid))
    (if (>= (float-time) deadline)
        (progn
          (zerostack--append-local-line
           "restart failed: daemon did not exit; no replacement started" 'zs-error)
          (when (bound-and-true-p zerostack--detached-restart)
            (message "Detached restart failed: daemon %s did not exit" pid)
            (setq zerostack--detached-restart nil)
            (kill-buffer (current-buffer))))
      (let ((buffer (current-buffer)))
        (setq zerostack--startup-timer
              (run-at-time 0.05 nil
                           (lambda ()
                             (when (buffer-live-p buffer)
                               (with-current-buffer buffer
                                 (zerostack--restart-after-exit args pid deadline)))))))))
   (t
    (setq zerostack--socket nil zerostack--pid nil)
    (zerostack--start-server args))))

(defun zerostack--restart-detached-session (session)
  "Restart detached SESSION using a temporary, undisplayed controller buffer."
  (let* ((default-directory (file-name-as-directory
                             (zerostack--host-path zerostack--host (plist-get session :cwd))))
         (buffer (generate-new-buffer " *zerostack detached restart*")))
    (condition-case err
        (with-current-buffer buffer
          (zerostack-mode)
          (setq-local zerostack--detached-restart t)
          (setq zerostack--session (plist-get session :id)
                zerostack--socket (plist-get session :socket)
                zerostack--pid (plist-get session :pid))
          (zerostack-restart-daemon))
      (error
       (kill-buffer buffer)
       (signal (car err) (cdr err))))))

;;;###autoload
(defun zerostack-restart-idle-sessions ()
  "Restart idle sessions on the machine at point, including detached daemons."
  (interactive)
  (let* ((zerostack--host (or zerostack--host (get-text-property (point) 'zerostack-machine)))
         (machine (zerostack-board--machine zerostack--host))
         (zerostack--restarting-idle t)
         (zerostack-board--snapshot
          (if zerostack--host
              (or (and machine (not (zerostack-machine-error machine))
                       (zerostack-machine-snapshot machine))
                  (user-error "Refresh the board before restarting sessions on %s" zerostack--host))
            (zerostack-board--fetch)))
         (seen (make-hash-table :test 'equal))
         (restarted 0) (skipped 0) (failed 0))
    (dolist (session (zerostack-board--all-sessions))
      (let* ((id (plist-get session :id))
             (buffer (zerostack--find-chat-buffer id (plist-get session :socket))))
        (when (and (plist-get session :alive) (not (gethash id seen)))
          (puthash id t seen)
          (if (or (and (or zerostack--host (plist-get session :activity))
                       (not (equal (plist-get session :activity) "idle")))
                  (and buffer (with-current-buffer buffer
                                (or zerostack--startup-timer (and zerostack--host (zerostack--startup-active-p)) (zerostack--execution-active-p)))))
              (cl-incf skipped)
            (condition-case err
                (progn
                  (if buffer
                      (with-current-buffer buffer
                        (setq zerostack--pid (plist-get session :pid)
                              zerostack--socket (plist-get session :socket))
                        (zerostack-restart-daemon))
                    (zerostack--restart-detached-session session))
                  (cl-incf restarted))
              (error
               (cl-incf failed)
               (message "Could not restart %s: %s" id (error-message-string err))))))))
    (message "Requested restart of %d idle sessions; skipped %d busy/starting, %d failed"
             restarted skipped failed)))

(defun zerostack-disconnect ()
  "Disconnect from zerostack without stopping its persistent daemon."
  (interactive)
  (zerostack--cleanup-clipboard-temp-files)
  (zerostack--restore-prompts)
  (zerostack--reset-execution)
  (zerostack--apply-memory-activity nil)
  (zerostack--delete-current-processes)
  (zerostack--append-local-line "disconnected" 'zs-muted))

(defun zerostack--handle-form (form)
  "Handle one decoded protocol FORM."
  (pcase (car-safe form)
    ((guard (derived-mode-p 'zerostack-login-mode))
     (unless (and (memq (car-safe form) '(login error)) (zerostack--login-reply (cdr form)))
       (zerostack--login-finish "Unexpected login response")))
    ('ready (zerostack--handle-ready (cdr form)))
    ('btw (zerostack--btw-reply (cdr form)))
    ('ok (zerostack--handle-ok (cdr form)))
    ('login (zerostack--login-reply (cdr form)))
    ('error (unless (or (zerostack--login-reply (cdr form))
                        (zerostack--btw-reply (cdr form)))
              (zerostack--handle-error (cdr form))))
    ('sessions (zerostack--handle-sessions (cdr form)))
    ('status (zerostack--handle-status (cdr form)))
    ('timing (zerostack--handle-timing (cdr form)))
    ('event (zerostack--handle-event (cdr form)))
    (_ (zerostack--append-local-line (format "unknown form: %S" form) 'zs-error))))

(defun zerostack--handle-ready (plist)
  "Handle ready PLIST."
  (when (and zerostack--host zerostack--session
             (not (equal zerostack--session (plist-get plist :session))))
    (zerostack-disconnect)
    (error "Unexpected session identity from %s" zerostack--host))
  (setq zerostack--protocol (plist-get plist :protocol)
        zerostack--session (plist-get plist :session)
        zerostack--pid (plist-get plist :pid)
        zerostack--socket (zerostack--normalize-socket (plist-get plist :socket)))
  (unless (zerostack--dedupe-current-chat-buffer)
    (zerostack--rename-chat-buffer))
  (let ((files zerostack--fork-files))
    (setq zerostack--fork-files nil)
    (dolist (file files)
      (zerostack-add-file (zerostack--host-path zerostack--host file)))))

(defun zerostack--handle-ok (plist)
  "Handle ok PLIST."
  ;; Permission answers use their own request numbers, which may coincide
  ;; with a pending prompt.  Only a turn or queue receipt accepts the input.
  (when (or (plist-member plist :turn) (plist-member plist :queued))
    (setq zerostack--unacknowledged
          (assq-delete-all (plist-get plist :request) zerostack--unacknowledged)))
  (when-let ((name (plist-get plist :renamed))) (zerostack--set-session-metadata name))
  (when-let ((text (plist-get plist :draft))) (zerostack--insert-input text))
  (when (plist-member plist :history)
    (run-at-time 0 nil #'zerostack--choose-history (current-buffer) (plist-get plist :history)))
  (when-let ((title (plist-get plist :report)))
    (zerostack--show-report title (plist-get plist :body)))
  (when-let ((cols (plist-get plist :cols)))
    (setq zerostack--cols cols))
  (zerostack--update-provider-model plist)
  (when (plist-member plist :active)
    (zerostack--update-loop-state plist))
  (when-let ((message (plist-get plist :message)))
    (zerostack--append-local-line message 'zs-muted))
  (when-let ((text (plist-get plist :text)))
    (zerostack--insert-input (format "%s" text)))
  (when (plist-member plist :compacted)
    (when (plist-get plist :compacted)
      (zerostack-render))
    (zerostack--set-thinking nil)
    (zerostack--set-status nil))
  (when-let ((session (plist-get plist :fork-session)))
    ;; Keep subsequent forms from the source socket in the source buffer.
    (save-current-buffer
      (with-current-buffer
          (zerostack (list "--session" session)
                     (plist-get plist :fork-title)
                     (plist-get plist :fork-cwd) nil session)
        (setq zerostack--fork-files (plist-get plist :fork-files))
        (when-let ((text (plist-get plist :fork-text)))
          (zerostack--insert-input text))))))

(defun zerostack--update-provider-model (plist)
  "Update provider/model buffer-local state from PLIST."
  (when-let ((provider (plist-get plist :provider)))
    (setq zerostack--provider (format "%s" provider)))
  (when-let ((model (plist-get plist :model)))
    (setq zerostack--model (format "%s" model)))
  (when-let ((provider (plist-get plist :subagent-provider)))
    (setq zerostack--subagent-provider (format "%s" provider)))
  (when-let ((model (plist-get plist :subagent-model)))
    (setq zerostack--subagent-model (format "%s" model)))
  (when (plist-member plist :subagent-models)
    (setq zerostack--subagent-models
          (mapcar (lambda (model) (format "%s" model))
                  (plist-get plist :subagent-models))))
  (when-let ((tokens (plist-get plist :tokens)))
    (setq zerostack--tokens tokens))
  (when-let ((tokens (plist-get plist :reasoning-tokens)))
    (setq zerostack--reasoning-tokens tokens))
  (when-let ((window (plist-get plist :context-window)))
    (setq zerostack--context-window window))
  (when-let ((level (plist-get plist :thinking)))
    (setq zerostack--thinking-level (format "%s" level)))
  (when (plist-member plist :fast-mode-available)
    (setq zerostack--fast-mode-available (eq (plist-get plist :fast-mode-available) t)))
  (when (plist-member plist :fast-mode)
    (setq zerostack--fast-mode (eq (plist-get plist :fast-mode) t)))
  (when (plist-member plist :reasoning-effort-supported)
    (setq zerostack--reasoning-effort-supported
          (not (null (plist-get plist :reasoning-effort-supported)))))
  (when (plist-member plist :reasoning-effort)
    (setq zerostack--reasoning-effort
          (when-let ((effort (plist-get plist :reasoning-effort)))
            (format "%s" effort))))
  (when (plist-member plist :reasoning-efforts)
    (setq zerostack--reasoning-efforts
          (cl-remove-if-not #'stringp (plist-get plist :reasoning-efforts))))
  (when (and (markerp zerostack--prompt-start-marker)
             (markerp zerostack--input-marker)
             (marker-position zerostack--prompt-start-marker)
             (marker-position zerostack--input-marker))
    (zerostack--refresh-prompt)))

(defun zerostack--handle-error (plist)
  "Handle error PLIST."
  (let ((request (plist-get plist :request)))
    (cond
     ((assq request zerostack--unacknowledged)
      (zerostack--restore-prompts request)
      ;; A rejected follow-up does not terminate the active turn.  Ask for
      ;; current activity instead of dismissing permissions or loop state.
      (when (or zerostack--btw-source (process-live-p zerostack--process)) (zerostack--request-metadata)))
     ((equal zerostack--status "compacting...")
      (zerostack--set-thinking nil)
      (zerostack--set-status nil))))
  (zerostack--append-local-line
   (format "error: %s" (or (plist-get plist :message) plist))
   'zs-error))

(defun zerostack--handle-sessions (plist)
  "Handle sessions response PLIST."
  (let ((items (plist-get plist :items)))
    (if items
        (zerostack--set-notice (format "sessions: %d live" (length items)))
      (zerostack--set-notice "sessions: none"))))

(defun zerostack--handle-timing (plist)
  "Show timing response PLIST in a separate buffer."
  (let ((buffer (get-buffer-create
                 (format "*zerostack timing: %s*" (or zerostack--session "session"))))
        (message (or (plist-get plist :message) "no timing data")))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert message "\n")
        (special-mode)))
    (display-buffer buffer)))

(defun zerostack--handle-status (plist)
  "Handle status response PLIST."
  (let* ((request (plist-get plist :request))
         (session (plist-get plist :session))
         (internal (and zerostack--metadata-status-request
                        (equal request zerostack--metadata-status-request))))
    (zerostack--set-session-metadata (plist-get session :title)
                                     (plist-get session :cwd)
                                     (plist-get session :cwd))
    (zerostack--update-provider-model session)
    ;; Attachment replays outstanding questions and permissions before status.
    (pcase (plist-get session :activity)
      ("idle" (zerostack--reset-execution))
      ("running"
       (zerostack--clear-pending-permissions)
       (zerostack--set-thinking t))
      ((or "waiting-permission" "waiting-input") (zerostack--set-thinking t)))
    (zerostack--apply-memory-activity (plist-get session :memory))
    (when internal
      (setq zerostack--metadata-status-request nil)
      (when-let ((text zerostack--initial-prompt))
        (setq zerostack--initial-prompt nil)
        (unless (string-empty-p text) (zerostack-send-prompt text))))
    (unless internal
      (zerostack--set-notice
       (format "status: %s pid:%s"
               (plist-get session :session)
               (plist-get session :pid))))))

(defun zerostack--handle-event (plist)
  "Handle event PLIST."
  (pcase (plist-get plist :type)
    ('track-handoff (zerostack--relay-handoff plist))
    ('memory-activity (zerostack--apply-memory-activity (plist-get plist :ops)))
    ((or 'html_preview 'html_render) (zerostack--html-request plist))
    ('session-render
     (zerostack--clear-render-caches)
     (zerostack--replace-lines (or (plist-get plist :replace-from) 0)
                               (or (plist-get plist :lines) nil)))
    ('session-prepend
     (zerostack--queue-prepend-lines (or (plist-get plist :lines) nil)))
    ((or 'user-render 'assistant-render 'reasoning-render 'tool-render 'error-render 'retry-render 'notice-render 'hindsight-render)
     (when (memq (plist-get plist :type)
                 '(user-render assistant-render reasoning-render tool-render retry-render))
       (zerostack--set-thinking t)
       (unless zerostack--status
         (zerostack--set-status "thinking...")))
     (zerostack--flush-backfill)
     (zerostack--replace-lines (or (plist-get plist :replace-from) 0)
                               (or (plist-get plist :lines) nil)))
    ('fast-mode
     (zerostack--update-provider-model plist))
    ('plan-row (zerostack--update-plan (car (plist-get plist :lines))))
    ('activity-row
     (zerostack--update-activity-row plist)
     (when-let* ((line (car (plist-get plist :lines)))
                 (artifact (plist-get line :artifact))
                 ((eq (plist-get artifact :kind) 'activity-log))
                 (path (plist-get artifact :path))
                 ;; Never block the protocol filter on a TRAMP round-trip.
                 ((not zerostack--host))
                 (buffer (get-buffer (zerostack--activity-buffer-name path))))
       (with-current-buffer buffer
         (when (equal path zerostack--activity-path)
           (condition-case err
               (zerostack-activity-refresh)
             (error (message "Activity refresh: %s" (error-message-string err))))))))
    ('tool-row
     (zerostack--flush-backfill)
     (when-let ((index (cl-position-if
                       (lambda (marker)
                         (and (equal (get-text-property marker 'zerostack-message-index)
                                     (plist-get plist :message-index))
                              (eq (get-text-property marker 'zerostack-message-role) 'tool-call)))
                       zerostack--line-markers)))
       (zerostack--replace-lines index (plist-get plist :lines) 1)))
    ('loop-started
     (zerostack--update-loop-state plist)
     (zerostack--set-thinking t))
    ('loop-iteration
     (zerostack--update-loop-state plist)
     (zerostack--set-thinking t))
    ('loop-stopped
     (setq zerostack--loop-active nil
           zerostack--loop-label nil)
     (zerostack--clear-pending-permissions)
     (zerostack--set-thinking nil)
     (zerostack--set-status nil)
     (zerostack--set-notice
      (if (eq (plist-get plist :reason) 'max)
          "loop stopped: max iterations reached"
        "loop stopped")))
    ('goal-nudge
     (zerostack--clear-pending-permissions)
     (zerostack--set-thinking t)
     (zerostack--set-status "continuing goal")
     (when-let ((message (plist-get plist :message)))
       (zerostack--set-notice message))
     (zerostack-board--refresh-if-visible))
    ('compact-started
     (zerostack--set-status "compacting...")
     (zerostack--set-thinking t))
    ((or 'compact-done 'compact-finished)
     (zerostack--update-provider-model plist)
     (if (and (eq (plist-get plist :compacted) t)
              (or (eq (plist-get plist :mid-turn) t)
                  (eq (plist-get plist :auto) t)))
         (progn
           (zerostack--set-thinking t)
           (zerostack--set-status "continuing..."))
       (when (plist-get plist :compacted)
         (zerostack-render))
       (zerostack--set-thinking nil)
       (zerostack--set-status nil))
     (zerostack-board--refresh-if-visible))
    ('tool-call
     (zerostack--set-thinking t))
    ('subagent-tool-call
     (zerostack--set-thinking t))
    ('tool-result
     (zerostack--set-thinking t)
     (unless (plist-get plist :compact)
       (zerostack--remember-artifact (plist-get plist :artifact))))
    ('reasoning
     (zerostack--set-thinking t)
     (zerostack--remember-artifact (plist-get plist :artifact)))
    ('session-title
     (zerostack--set-session-metadata (plist-get plist :title))
     (zerostack-board--refresh-if-visible))
    ('question-request
     (unless (cl-find (plist-get plist :request) zerostack--questions
                      :key (lambda (q) (plist-get q :request)))
       (zerostack--set-questions (append zerostack--questions (list plist)))
       (zerostack--notify-needs-input
        (format "question #%s: %s"
                (plist-get plist :request)
                (zerostack--status-text (or (plist-get plist :question) "question"))))
       (zerostack-board--refresh-if-visible)))
    ('question-answered
     (zerostack--set-questions
      (cl-remove (plist-get plist :request) zerostack--questions
                 :key (lambda (q) (plist-get q :request))))
     (zerostack-board--refresh-if-visible))
    ('permission-request
     (zerostack--handle-permission-request plist)
     (zerostack-board--refresh-if-visible))
    ('permission-answered
     (when-let ((request (plist-get plist :request)))
       (remhash request zerostack--pending-permissions))
     (zerostack--refresh-permission-status)
     (zerostack-board--refresh-if-visible))
    ('completion-call
     (zerostack--set-thinking t)
     (zerostack--update-provider-model plist))
    ('retry
     (zerostack--set-thinking t))
    ('done
     (zerostack--update-provider-model plist)
     (zerostack--clear-pending-permissions)
     (zerostack--set-thinking nil)
     (unless zerostack--loop-active
       (zerostack--set-status nil))
     (zerostack-board--refresh-if-visible))
    ('latex-preview-ready
     (zerostack--handle-latex-preview-ready (plist-get plist :items)))
    ('aborted
     (zerostack--clear-pending-permissions)
     (setq zerostack--loop-active nil
           zerostack--loop-label nil)
     (zerostack--set-thinking nil)
     (zerostack--set-status nil)
     (zerostack--set-notice "aborted"))
    ('error
     (zerostack--clear-pending-permissions)
     (setq zerostack--loop-active nil
           zerostack--loop-label nil)
     (zerostack--set-thinking nil)
     (when-let ((message (plist-get plist :message)))
       (zerostack--set-notice message)))
    (_
     ;; An unknown type means this Emacs is running an older zerostack.el than
     ;; the daemon it talks to. Say so, instead of leaving a bare event name.
     (zerostack--append-local-line
      (format "unhandled event %S: this Emacs runs an older zerostack.el; reload %s"
              (plist-get plist :type)
              (or (bound-and-true-p zerostack--loaded-file) "emacs/zerostack.el"))
      'zs-error))))

(defun zerostack--update-loop-state (plist)
  "Update local loop state from PLIST."
  (setq zerostack--loop-active (eq (plist-get plist :active) t)
        zerostack--loop-label (plist-get plist :label))
  (if zerostack--loop-active
      (zerostack--set-status
       (format "loop %s" (or zerostack--loop-label
                             (plist-get plist :iteration)
                             "active")))
    (setq zerostack--loop-label nil)))

(defun zerostack--handle-permission-request (plist)
  "Handle permission request event PLIST."
  (let ((request (plist-get plist :request)))
    (puthash request plist zerostack--pending-permissions)
    (zerostack--refresh-permission-status)
    (zerostack--notify-needs-input
     (format "permission #%s %s"
             request
             (or (plist-get plist :tool) "tool")))))

(defun zerostack--needs-input-p ()
  "Return non-nil when the current session is waiting for user input."
  (or (and zerostack--questions t) (zerostack--pending-permissions-p)))

(defun zerostack--pending-permissions-p ()
  "Return non-nil when the current session is waiting for permission."
  (and (hash-table-p zerostack--pending-permissions)
       (> (hash-table-count zerostack--pending-permissions) 0)))

(defun zerostack--first-pending-permission ()
  "Return one pending permission plist, preferring the lowest request id."
  (let (best-key best-value)
    (when (hash-table-p zerostack--pending-permissions)
      (maphash
       (lambda (key value)
         (when (or (null best-key) (< key best-key))
           (setq best-key key
                 best-value value)))
       zerostack--pending-permissions))
    best-value))

(defun zerostack--pending-permission-list ()
  "Return pending permission plists sorted by request id."
  (let (items)
    (when (hash-table-p zerostack--pending-permissions)
      (maphash (lambda (_request plist) (push plist items))
               zerostack--pending-permissions))
    (sort items (lambda (left right)
                  (< (or (plist-get left :request) 0)
                     (or (plist-get right :request) 0))))))

(defun zerostack--clear-pending-permissions ()
  "Clear pending permission state and refresh the prompt line."
  (when zerostack--questions (zerostack--set-questions nil))
  (when (hash-table-p zerostack--pending-permissions)
    (clrhash zerostack--pending-permissions))
  (when (and (markerp zerostack--prompt-start-marker)
             (marker-position zerostack--prompt-start-marker))
    (zerostack--refresh-prompt)
    (zerostack--refresh-permission-buttons)))

(defun zerostack--refresh-permission-status ()
  "Refresh the single-line prompt status for pending permissions."
  (if-let ((permission (zerostack--first-pending-permission)))
      (zerostack--set-status
       (format "permission #%s %s"
               (plist-get permission :request)
               (or (plist-get permission :tool) "tool")))
    (zerostack--set-status nil))
  (zerostack--refresh-permission-buttons))

(defun zerostack--refresh-permission-buttons ()
  "Refresh clickable pending-permission buttons below the input prompt."
  (zerostack--ensure-prompt)
  (zerostack--without-undo
    (let ((saved-point (copy-marker (point) nil))
          (input-end (marker-position zerostack--controls-start-marker))
          (inhibit-read-only t))
      (unwind-protect
          (progn
            (set-marker-insertion-type zerostack--controls-start-marker nil)
            (delete-region input-end (point-max))
            (goto-char input-end)
            (when (zerostack--pending-permissions-p)
              (insert (propertize "\npermission: "
                                  'face 'zerostack-muted-face
                                  'read-only t
                                  'rear-nonsticky t))
              (let ((first t))
                (dolist (permission (zerostack--pending-permission-list))
                  (unless first
                    (insert (propertize "  " 'read-only t 'rear-nonsticky t)))
                  (setq first nil)
                  (zerostack--insert-permission-buttons permission))))
            (set-marker zerostack--controls-start-marker input-end)
            (set-marker-insertion-type zerostack--controls-start-marker t)
            (goto-char (min (marker-position zerostack--controls-start-marker)
                            (marker-position saved-point))))
        (set-marker saved-point nil)))))

(defun zerostack--insert-permission-buttons (permission)
  "Insert buttons for one pending PERMISSION request."
  (let* ((request (plist-get permission :request))
         (tool (or (plist-get permission :tool) "tool"))
         (input (or (plist-get permission :input) "")))
    (insert (propertize (format "#%s %s " request tool)
                        'face 'zerostack-muted-face
                        'read-only t
                        'rear-nonsticky t))
    (zerostack--insert-permission-button "allow once" permission 'allow-once)
    (insert (propertize " " 'read-only t 'rear-nonsticky t))
    (zerostack--insert-permission-button "allow always" permission 'allow-always)
    (insert (propertize " " 'read-only t 'rear-nonsticky t))
    (zerostack--insert-permission-button "deny" permission 'deny)
    (unless (string-empty-p input)
      ;; The generic status excerpt is too short to review what the assistant
      ;; will store or send to another machine. Show the complete arguments.
      (insert (propertize (if (member tool '("track_propose" "track_create" "track_update"))
                              (concat "\n  " (if (equal tool "track_propose")
                                                 "Send to personal agent: " "Save: ")
                                      input)
                            (format "  %s" (zerostack--status-text input)))
                          'face 'zerostack-muted-face
                          'read-only t
                          'rear-nonsticky t)))))

(defun zerostack--insert-permission-button (label permission decision)
  "Insert a clickable permission button LABEL for PERMISSION/DECISION."
  (insert-text-button
   label
   'face 'zerostack-link-face
   'read-only t
   'rear-nonsticky t
   'mouse-face 'highlight
   'follow-link t
   'help-echo (format "%s permission #%s"
                      (capitalize (replace-regexp-in-string "-" " " (symbol-name decision)))
                      (plist-get permission :request))
   'zerostack-permission permission
   'zerostack-decision decision
   'action (lambda (button)
             (zerostack--permission-button-action button))))

(defun zerostack--permission-button-action (button)
  "Answer the pending permission represented by BUTTON."
  (let* ((permission (button-get button 'zerostack-permission))
         (decision (button-get button 'zerostack-decision))
         (request (plist-get permission :request))
         (pattern (when (eq decision 'allow-always)
                    (read-string "Allow-always pattern: "
                                 (or (plist-get permission :suggested-pattern) "")))))
    (zerostack-permission-answer request decision pattern)))

(defun zerostack--queue-prepend-lines (lines)
  "Queue older rendered logical LINES for idle backfill."
  (when lines
    (setq zerostack--backfill-queue (append zerostack--backfill-queue (list lines)))
    (unless (timerp zerostack--backfill-timer)
      (setq zerostack--backfill-timer
            (run-at-time 0.01 0.01 #'zerostack--backfill-step (current-buffer))))))

(defun zerostack--flush-backfill ()
  "Insert all queued history before applying an indexed render event."
  (when (timerp zerostack--backfill-timer)
    (cancel-timer zerostack--backfill-timer))
  (setq zerostack--backfill-timer nil)
  (while zerostack--backfill-queue
    (zerostack--prepend-lines (pop zerostack--backfill-queue))))

(defun zerostack--backfill-step (buffer)
  "Insert one queued history chunk into BUFFER."
  (if (not (buffer-live-p buffer))
      (when (timerp zerostack--backfill-timer)
        (cancel-timer zerostack--backfill-timer))
    (with-current-buffer buffer
      (if zerostack--backfill-queue
          (let ((lines (pop zerostack--backfill-queue)))
            (zerostack--prepend-lines lines))
        (when (timerp zerostack--backfill-timer)
          (cancel-timer zerostack--backfill-timer))
        (setq zerostack--backfill-timer nil)))))

(defun zerostack--activity-start-marker (marker)
  "Return the cached activity start corresponding to logical line MARKER."
  (and marker zerostack--activity-rows
       (get-text-property marker 'zerostack-activity-artifact)
       (car (gethash (get-text-property marker 'zerostack-message-index)
                     zerostack--activity-rows))))

(defun zerostack--prepend-lines (lines)
  "Insert rendered logical LINES before the current transcript."
  (zerostack--ensure-prompt)
  (when lines
    (zerostack--without-undo
      (let* ((saved-point (copy-marker (point) nil))
             (first-marker (car zerostack--line-markers))
             (activity-marker (zerostack--activity-start-marker first-marker)))
        (when first-marker
          (set-marker-insertion-type first-marker t))
        (when activity-marker
          (set-marker-insertion-type activity-marker t))
        (unwind-protect
            (let ((new-markers nil)
                  (inhibit-read-only t)
                  (start (if first-marker
                             (marker-position first-marker)
                           (marker-position zerostack--notice-start-marker))))
              (save-excursion
                (goto-char start)
                (dolist (line lines)
                  (let ((marker (copy-marker (point) nil)))
                    (push marker new-markers)
                    (zerostack--insert-wire-line line)))
                (setq zerostack--line-markers
                      (append (nreverse new-markers) zerostack--line-markers))))
          (when first-marker
            (set-marker-insertion-type first-marker nil))
          (when activity-marker
            (set-marker-insertion-type activity-marker nil))
          (goto-char saved-point)
          (set-marker saved-point nil))))))

(defun zerostack--replace-lines (replace-from lines &optional replace-count)
  "Replace rendered logical lines from REPLACE-FROM with LINES."
  (zerostack--ensure-prompt)
  (zerostack--without-undo
    (let ((saved-point (copy-marker (point) nil)))
      (unwind-protect
          (let* ((keep (min (max 0 replace-from) (length zerostack--line-markers)))
                 (prefix (cl-subseq zerostack--line-markers 0 keep))
                 (new-markers nil)
                 (start (if (< keep (length zerostack--line-markers))
                            (marker-position (nth keep zerostack--line-markers))
                          (marker-position zerostack--notice-start-marker)))
                 (stop (if replace-count
                           (min (+ keep replace-count) (length zerostack--line-markers))
                         (length zerostack--line-markers)))
                 (suffix (nthcdr stop zerostack--line-markers))
                 (activity-marker (zerostack--activity-start-marker (car suffix)))
                 (end (if suffix (marker-position (car suffix))
                        (marker-position zerostack--notice-start-marker)))
                 (old-tail (cl-subseq zerostack--line-markers keep stop))
                 (inhibit-read-only t))
            (when suffix (set-marker-insertion-type (car suffix) t))
            (when activity-marker (set-marker-insertion-type activity-marker t))
            (mapc (lambda (marker) (set-marker marker nil)) old-tail)
            (setq zerostack--line-markers prefix)
            (remove-overlays start end 'zerostack-latex t)
            (delete-region start end)
            (goto-char start)
            (dolist (line lines)
              (let ((marker (copy-marker (point) nil)))
                (push marker new-markers)
                (zerostack--insert-wire-line line)))
            (if suffix
                (set-marker-insertion-type (car suffix) nil)
              (set-marker zerostack--notice-start-marker (point)))
            (when activity-marker (set-marker-insertion-type activity-marker nil))
            (setq zerostack--line-markers (append prefix (nreverse new-markers) suffix))
            (goto-char saved-point))
        (set-marker saved-point nil)))))

(defun zerostack--update-activity-row (plist)
  "Replace only the addressed activity row, or defer it until backfill arrives."
  (when-let* ((index (plist-get plist :message-index))
              (line (car (plist-get plist :lines))))
    (let* ((markers (and zerostack--activity-rows (gethash index zerostack--activity-rows)))
           (start (and markers (marker-position (car markers))))
           (end (and markers (marker-position (cadr markers)))))
      (if (and start end (< start end)
               (equal (get-text-property start 'zerostack-message-index) index)
               (eq (plist-get (get-text-property start 'zerostack-activity-artifact) :kind) 'activity-log))
          (zerostack--without-undo
            (let ((saved-point (copy-marker (point) nil))
                  (row-offset (and (>= (point) start) (< (point) end) (- (point) start)))
                  (old-end (copy-marker end t))
                  (inhibit-read-only t))
              (unwind-protect
                  (progn
                    (goto-char start)
                    (zerostack--insert-wire-line line t)
                    (let ((new-end (point)))
                      (delete-region new-end old-end)
                      (if row-offset
                          (goto-char (+ start (min row-offset (1- (- new-end start)))))
                        (goto-char saved-point))))
                (set-marker old-end nil)
                (set-marker saved-point nil))))
        (when markers
          (mapc (lambda (marker) (set-marker marker nil)) markers)
          (remhash index zerostack--activity-rows))
        (unless zerostack--pending-activity-rows
          (setq zerostack--pending-activity-rows (make-hash-table :test 'eql)))
        (puthash index line zerostack--pending-activity-rows)))))

(defvar-local zerostack--latest-plan nil)
(defvar-local zerostack--plan-progress nil)

(defvar zerostack--plan-map
  (let ((map (make-sparse-keymap)))
    (dolist (key '("RET" "TAB" "<mouse-1>"))
      (define-key map (kbd key) #'zerostack-plan-toggle))
    map))

(defun zerostack--plan-current (items)
  (cl-find-if (lambda (item) (equal (plist-get item :status) "in_progress")) items))

(defun zerostack--plan-closed (items)
  (cl-every (lambda (item) (member (plist-get item :status) '("completed" "cancelled"))) items))

(defun zerostack--plan-count (items)
  (format "%d/%d" (cl-count "completed" items :key (lambda (i) (plist-get i :status)) :test #'equal)
          (length items)))

(defun zerostack--plan-summary (items)
  (let ((item (or (zerostack--plan-current items)
                  (cl-find-if (lambda (i) (equal (plist-get i :status) "pending")) items))))
    (truncate-string-to-width
     (string-join (split-string (or (plist-get item :text) "")) " ")
     (max 10 (- (or zerostack--cols zerostack-default-cols) 22)) nil nil "…")))

(defun zerostack--plan-text (line folded)
  "Render LINE as one logical row, even when the checklist spans several lines."
  (let* ((width (or zerostack--cols zerostack-default-cols))
         (items (plist-get line :plan))
         (closed (zerostack--plan-closed items))
         (heading (cond ((null items) "Plan cleared")
                        ((not closed) "Plan")
                        ((cl-some (lambda (i) (equal (plist-get i :status) "cancelled")) items) "Plan closed")
                        (t "Plan complete"))))
    (with-temp-buffer
      (setq-local zerostack--cols width)
      (insert (propertize (concat (if folded "▸  " "▾  ") heading) 'face 'bold)
              (propertize (concat "   " (zerostack--plan-count items)) 'face 'zerostack-muted-face))
      (if folded
          (unless closed (insert "   " (zerostack--plan-summary items)))
        (dolist (item items)
          (let* ((status (plist-get item :status))
                 (mark (pcase status ("completed" "✓") ("in_progress" "●") ("cancelled" "–") (_ "○")))
                 (face (pcase status ("completed" 'success) ("in_progress" 'font-lock-keyword-face) (_ 'zerostack-muted-face))))
            (insert "\n   " (propertize mark 'face face) "  "
                    (propertize (with-temp-buffer
                                  (insert (string-join (split-string (plist-get item :text)) " "))
                                  (let ((fill-column (max 15 (- width 6))) (sentence-end-double-space nil))
                                    (fill-region (point-min) (point-max)))
                                  (replace-regexp-in-string "\n" "\n      " (buffer-string)))
                                'face (if (member status '("completed" "cancelled")) 'zerostack-muted-face 'default)
                                'wrap-prefix "      " 'help-echo (concat "Priority: " (plist-get item :priority)))))))
      (unless folded (insert "\n"))
      (propertize (buffer-string) 'zerostack-plan line 'zerostack-folded folded
                  'keymap zerostack--plan-map 'mouse-face 'highlight))))

(defun zerostack-plan-toggle (&optional event)
  "Fold or expand the plan at point."
  (interactive (list last-nonmenu-event))
  (when (mouse-event-p event) (mouse-set-point event))
  (when-let ((line (get-text-property (point) 'zerostack-plan)))
    (let ((start (or (previous-single-property-change (1+ (point)) 'zerostack-plan) (point-min)))
          (end (next-single-property-change (point) 'zerostack-plan))
          (folded (get-text-property (point) 'zerostack-folded))
          (inhibit-read-only t))
      (zerostack--without-undo
        (goto-char start)
        (insert (propertize (zerostack--plan-text line (not folded))
                            'zerostack-message-index (plist-get line :message-index)
                            'zerostack-message-role 'tool-result 'read-only t 'rear-nonsticky t))
        (delete-region (point) (+ (point) (- end start)))
        (goto-char start)))))

(defun zerostack--plan-scroll (_window start)
  "Show progress above the prompt when the latest open plan scrolls away."
  (when (and (markerp zerostack--prompt-start-marker) (marker-position zerostack--prompt-start-marker))
    (let* ((pos (and zerostack--latest-plan (marker-position zerostack--latest-plan)))
           (line (and pos (< pos start) (get-text-property pos 'zerostack-plan)))
           (items (plist-get line :plan))
           (progress (unless (zerostack--plan-closed items)
                       (format "●  %s  %s  [plan]\n" (zerostack--plan-count items) (zerostack--plan-summary items)))))
      (unless (equal progress zerostack--plan-progress)
        (setq zerostack--plan-progress progress)
        (zerostack--refresh-prompt)))))

(defun zerostack--plan-jump (&optional event)
  (interactive (list last-nonmenu-event))
  (when (mouse-event-p event) (mouse-set-point event))
  (goto-char zerostack--latest-plan)
  (recenter 0))

(defun zerostack--update-plan (line)
  (zerostack--flush-backfill)
  (when-let ((index (cl-position-if
                     (lambda (m) (and (get-text-property m 'zerostack-plan)
                                      (equal (get-text-property m 'zerostack-message-index)
                                             (plist-get line :message-index))))
                     zerostack--line-markers)))
    (let ((marker (nth index zerostack--line-markers)))
      (when (get-text-property marker 'zerostack-folded) (setq line (plist-put line :folded t)))
      (zerostack--replace-lines index (list line) 1)
      (when-let ((win (get-buffer-window)))
        (zerostack--plan-scroll win (window-start win))))))

(defun zerostack--insert-wire-line (line &optional skip-artifact-cache)
  "Insert LINE at point; SKIP-ARTIFACT-CACHE avoids repeated cache lookup."
  (when (and zerostack--pending-activity-rows
             (eq (plist-get (plist-get line :artifact) :kind) 'activity-log))
    (when-let* ((index (plist-get line :message-index))
                (pending (gethash index zerostack--pending-activity-rows)))
      (setq line pending)
      (remhash index zerostack--pending-activity-rows)))
  (let* ((text (or (plist-get line :text) ""))
         (face (zerostack--face (or (plist-get line :face) 'zs-normal)))
         (spans (plist-get line :spans))
         (artifact (plist-get line :artifact))
         (latex (plist-get line :latex))
         (message-index (plist-get line :message-index))
         (role (plist-get line :role))
         (start (point)))
    (cond
     ((plist-member line :plan)
      (insert (zerostack--plan-text line (or (plist-get line :folded)
                                            (zerostack--plan-closed (plist-get line :plan)))))
      (add-text-properties start (point) '(read-only t rear-nonsticky t))
      (when (or (not zerostack--latest-plan) (>= start zerostack--latest-plan))
        (setq zerostack--latest-plan (copy-marker start nil))
        (add-hook 'window-scroll-functions #'zerostack--plan-scroll nil t)))
     (spans (zerostack--insert-wire-spans spans face))
     (t (insert text)
        (add-text-properties start (point) `(face ,face read-only t rear-nonsticky t))))
    (when message-index
      (add-text-properties
       start (point)
       `(zerostack-message-index ,message-index zerostack-message-role ,role)))
    (when artifact
      (unless skip-artifact-cache (zerostack--remember-artifact artifact))
      (zerostack--make-artifact-region
       (if (and (eq (plist-get artifact :kind) 'activity-log)
                (string-match "\\[activity\\]" text))
           (+ start (match-beginning 0))
         start)
       (point) artifact))
    (when-let* ((source (plist-get line :html))
                (valid (and zerostack-enable-html message-index (stringp source)
                            (<= (string-bytes source) (* 256 1024)))))
      (add-text-properties start (point)
                           (list 'zerostack-html-source source 'help-echo (plist-get line :title)))
      (add-hook 'window-scroll-functions #'zerostack--html-schedule-restore nil t)
      (add-hook 'window-configuration-change-hook #'zerostack--html-schedule-restore nil t)
      (zerostack--html-schedule-restore))
    (when latex
      (dolist (item latex)
        (zerostack--remember-latex item)))
    (insert (propertize "\n" 'read-only t 'rear-nonsticky t))
    (when (plist-get line :soft-wrap)
      (put-text-property (1- (point)) (point) 'zerostack-soft-wrap t))
    (when (eq (plist-get artifact :kind) 'activity-log)
      (add-text-properties start (point) `(zerostack-activity-artifact ,artifact))
      (unless zerostack--activity-rows
        (setq zerostack--activity-rows (make-hash-table :test 'eql)))
      (when-let ((old (gethash message-index zerostack--activity-rows)))
        (mapc (lambda (marker) (set-marker marker nil)) old))
      (puthash message-index (list (copy-marker start nil) (copy-marker (point) nil))
               zerostack--activity-rows)
      ;; Activity updates replace only the row, not its following widgets.
      (unless skip-artifact-cache
        (dolist (entry (reverse zerostack--html-rows))
          (when (and message-index (not (nth 3 entry)) (equal message-index (car entry)))
            (apply #'zerostack--html-insert (cdr entry))))))))

(defun zerostack--insert-wire-spans (spans fallback-face)
  "Insert line-local SPANS with protocol faces."
  (if spans
      (dolist (span spans)
        (let* ((start (point))
               (text (or (plist-get span :text) ""))
               (face (zerostack--face (or (plist-get span :face) 'zs-normal)))
               (image (plist-get span :image))
               (url (or (plist-get span :url) (and zerostack--host image))))
          (insert text)
          (add-text-properties
           start (point)
           `(face ,face read-only t rear-nonsticky t))
          (when (and (stringp url) (not (string-empty-p url)))
            (add-text-properties
             start (point)
             `(mouse-face highlight
                          help-echo ,url
                          keymap ,zerostack-url-map
                           follow-link t
                           zerostack-url ,url)))
           (when-let ((display (zerostack--markdown-image-display image)))
             (add-text-properties
              start (point)
              `(display ,display help-echo ,image)))))
    (let ((start (point)))
      (add-text-properties
       start (point)
       `(face ,fallback-face read-only t rear-nonsticky t)))))

(defun zerostack--markdown-image-path (path base)
  "Resolve local image PATH against BASE, or return nil for nonlocal URLs."
  (when (and (stringp path) (not (string-empty-p path)))
    (if (string-match-p "\\`[[:alpha:]][[:alnum:]+.-]*:" path)
        (ignore-errors
          (let* ((url (url-generic-parse-url path))
                 (host (url-host url))
                 (filename (url-filename url)))
            (when (and (equal (downcase (url-type url)) "file")
                       (or (null host) (string-empty-p host)
                           (equal (downcase host) "localhost"))
                       (not (url-user url))
                       (not (url-password url))
                       (not (url-portspec url))
                       (not (url-target url))
                       (not (string-match-p "?" filename))
                       (string-prefix-p "/" filename))
              (let ((decoded (decode-coding-string
                              (url-unhex-string filename) 'utf-8)))
                (unless (string-match-p "\0" decoded)
                  (expand-file-name decoded base))))))
      (expand-file-name path base))))
(defun zerostack--markdown-image-display (path)
  "Return an inline image descriptor for Markdown image PATH, or nil."
  (when (and (not zerostack--host) (stringp path) (not (string-empty-p path)))
    (let* ((base (or zerostack--worktree-dir zerostack--cwd default-directory))
           (resolved (zerostack--markdown-image-path path base))
           (type (and resolved (image-type-from-file-name resolved))))
      (when (and type
                 (not (file-remote-p resolved))
                 (file-readable-p resolved)
                 (image-type-available-p type))
        (ignore-errors
          (create-image resolved type nil
                        :ascent 'center
                        :max-width (window-body-width nil t)))))))

(define-derived-mode zerostack-archive-mode special-mode "zerostack-archive"
  "Read-only rendered conversation before compaction."
  (zerostack--setup-transcript-display))

(defun zerostack-open-archive (path)
  "Render the archive where it was created, using that host's archive checks."
  (let* ((cols (or zerostack--cols zerostack-default-cols))
         (cwd (or zerostack--cwd default-directory))
         (host zerostack--host)
         (args (list "--emacs-archive" path "--emacs-archive-cols" (number-to-string cols)))
         (show (lambda (lines)
                 (let ((buffer (get-buffer-create
                                (format "*zerostack archive: %s%s*"
                                        (if host (format "[%s] " host) "")
                                        (file-name-nondirectory path)))))
                   (with-current-buffer buffer
                     (zerostack-archive-mode)
                     (setq-local zerostack--host host)
                     (setq-local zerostack--cols cols)
                     (setq-local zerostack--cwd cwd)
                     (setq-local default-directory (zerostack--host-path host cwd))
                     (let ((inhibit-read-only t))
                       (erase-buffer)
                       (dolist (line lines) (zerostack--insert-wire-line line))
                       (goto-char (point-min))))
                   (pop-to-buffer buffer)))))
    (if host
        (zerostack--remote-request
         host args (lambda (output err)
                     (if err (message "Cannot open compaction archive: %s" err)
                       (funcall show (car (read-from-string output))))))
      (let ((stderr (make-temp-file "zerostack-archive-stderr-")))
        (unwind-protect
            (funcall show
                     (with-temp-buffer
                       (unless (eq 0 (apply #'call-process zerostack-command nil
                                             (list t stderr) nil args))
                         (user-error "Cannot open compaction archive: %s"
                                     (zerostack--file-text stderr)))
                       (goto-char (point-min))
                       (read (current-buffer))))
          (delete-file stderr))))))

(defvar zerostack--remote-forwards (make-hash-table :test 'equal)
  "SSH local forwards keyed by (HOST . REMOTE-PORT).")

(defun zerostack--proc-error-text (process stderr fallback)
  "Return error text for PROCESS from STDERR, or FALLBACK."
  (let* ((exit (and (processp process) (process-exit-status process)))
         (text (and (buffer-live-p stderr)
                    (string-trim (with-current-buffer stderr (buffer-string))))))
    (cond
     ((and text (not (string-empty-p text)))
      (if (and (integerp exit) (/= exit 0))
          (format "%s: %s" fallback text)
        text))
     ((and (integerp exit) (/= exit 0))
      (format "%s (exit %d)" fallback exit))
     (t fallback))))

(defun zerostack--free-local-port ()
  "Return an unused loopback TCP port."
  (let* ((server (make-network-process
                  :name "zerostack-free-port" :server t
                  :host "127.0.0.1" :service t :noquery t))
         (port (cadr (process-contact server))))
    (delete-process server)
    port))

(defun zerostack--port-accepting-p (port)
  "Return non-nil when 127.0.0.1:PORT accepts a TCP connection."
  (condition-case nil
      (let ((conn (open-network-stream "zerostack-port-check" nil
                                       "127.0.0.1" port)))
        (delete-process conn)
        t)
    (error nil)))

(defun zerostack--browse-local-url (url)
  "Open URL in the browser on the Emacs machine."
  (let ((default-directory (expand-file-name "~" "/")))
    (browse-url url)))

(defun zerostack--drop-remote-forward (key)
  "Stop and forget the forward at KEY."
  (let ((entry (gethash key zerostack--remote-forwards)))
    (when entry
      (remhash key zerostack--remote-forwards)
      (when-let ((timer (plist-get entry :timer)))
        (when (timerp timer) (cancel-timer timer)))
      (when-let ((process (plist-get entry :process)))
        (when (process-live-p process)
          (set-process-sentinel process #'ignore)
          (delete-process process)))
      (when-let ((stderr (plist-get entry :stderr)))
        (when (buffer-live-p stderr) (kill-buffer stderr))))))

(defun zerostack--settle-remote-forward (key error)
  "Finish forward KEY with ERROR, or expose its ready local port."
  (let* ((entry (gethash key zerostack--remote-forwards))
         (waiters (plist-get entry :waiters)))
    (when entry
      (if error
          (progn
            (zerostack--drop-remote-forward key)
            (dolist (callback waiters)
              (ignore-errors (funcall callback nil error))))
        (when-let ((timer (plist-get entry :timer)))
          (when (timerp timer) (cancel-timer timer)))
        (setq entry (plist-put (plist-put entry :timer nil) :status 'ready))
        (setq entry (plist-put entry :waiters nil))
        (puthash key entry zerostack--remote-forwards)
        (let ((port (plist-get entry :local-port)))
          (dolist (callback waiters)
            (ignore-errors (funcall callback port nil))))))))

(defun zerostack--poll-remote-forward (key)
  "Check whether forward KEY is accepting connections yet."
  (let ((entry (gethash key zerostack--remote-forwards)))
    (when (and entry (eq (plist-get entry :status) 'starting))
      (let ((process (plist-get entry :process))
            (local-port (plist-get entry :local-port)))
        (cond
         ((zerostack--port-accepting-p local-port)
          (zerostack--settle-remote-forward key nil))
         ((or (not (process-live-p process))
              (> (float-time) (plist-get entry :deadline)))
          (zerostack--settle-remote-forward
           key (zerostack--proc-error-text
                process (plist-get entry :stderr)
                (format "SSH forward to %s:%s failed"
                        (plist-get entry :host) (plist-get entry :remote-port))))))))))

(defun zerostack--forward-sentinel (process event)
  "Handle the SSH forward PROCESS EVENT."
  (when (memq (process-status process) '(exit signal failed closed))
    (let ((key (process-get process 'zerostack-forward-key)))
      (when key
        (let ((entry (gethash key zerostack--remote-forwards)))
          (when (and entry (eq process (plist-get entry :process)))
            (if (eq (plist-get entry :status) 'starting)
                (zerostack--settle-remote-forward
                 key (zerostack--proc-error-text
                      process (plist-get entry :stderr)
                      (format "SSH forward to %s stopped: %s"
                              (plist-get entry :host) (string-trim event))))
              (zerostack--drop-remote-forward key))))))))

(defun zerostack--start-remote-forward (host remote-port callback)
  "Start an SSH forward to REMOTE-PORT on HOST for CALLBACK."
  (let* ((key (cons host remote-port))
         (local-port (zerostack--free-local-port))
         (stderr (generate-new-buffer " *zerostack forward*"))
         (default-directory (expand-file-name "~" "/"))
         process)
    (condition-case error-data
        (progn
          (setq process
                (make-process
                 :name (format "zerostack-forward-%s-%s" host remote-port)
                 :buffer nil
                 :command (list "ssh" "-T" "-oBatchMode=yes" "-oConnectTimeout=8"
                                "-oExitOnForwardFailure=yes" "-oServerAliveInterval=15"
                                "-oServerAliveCountMax=2" "-oForwardAgent=no"
                                "-N" "-L"
                                (format "127.0.0.1:%d:127.0.0.1:%d" local-port remote-port)
                                "--" host)
                 :connection-type 'pipe :coding 'utf-8-unix :noquery t
                 :stderr stderr :sentinel #'zerostack--forward-sentinel))
          (process-put process 'zerostack-forward-key key)
          (let* ((entry (list :process process :stderr stderr :host host
                              :remote-port remote-port :local-port local-port
                              :status 'starting :waiters (list callback)
                              :deadline (+ (float-time) 12)))
                 (timer (run-at-time 0.05 0.05 #'zerostack--poll-remote-forward key)))
            (plist-put entry :timer timer)
            (puthash key entry zerostack--remote-forwards)))
      (error
       (kill-buffer stderr)
       (funcall callback nil (error-message-string error-data))))))

(defun zerostack--remote-forward (host remote-port callback)
  "Ensure a local forward to loopback REMOTE-PORT on HOST.
Call CALLBACK with (LOCAL-PORT nil), or (nil ERROR)."
  (let* ((key (cons host remote-port))
         (entry (gethash key zerostack--remote-forwards)))
    (cond
     ((and entry (eq (plist-get entry :status) 'ready)
           (process-live-p (plist-get entry :process)))
      (funcall callback (plist-get entry :local-port) nil))
     ((and entry (eq (plist-get entry :status) 'starting))
      (puthash key
               (plist-put entry :waiters (cons callback (plist-get entry :waiters)))
               zerostack--remote-forwards))
     (t
      (when entry (zerostack--drop-remote-forward key))
      (zerostack--start-remote-forward host remote-port callback)))))

(defun zerostack--cleanup-remote-forwards ()
  "Stop SSH forwards started for remote links."
  (let (keys)
    (maphash (lambda (key _entry) (push key keys))
             zerostack--remote-forwards)
    (dolist (key keys) (zerostack--drop-remote-forward key))))

(add-hook 'kill-emacs-hook #'zerostack--cleanup-remote-forwards)

(defun zerostack--loopback-host-p (host)
  "Return non-nil when HOST is a loopback name or address."
  (let ((host (downcase host)))
    (or (member host '("localhost" "localhost." "[::1]" "::1" "127.0.0.1"))
        (and (string-match-p
              "\\`127\\.[0-9]+\\.[0-9]+\\.[0-9]+\\'" host)
             (cl-every (lambda (part) (<= 0 part 255))
                       (mapcar #'string-to-number (split-string host "\\.")))))))

(defun zerostack--remote-loopback-url (url)
  "Return (SCHEME PORT REST) for a loopback HTTP URL, else nil."
  (let ((case-fold-search t))
    (when (string-match
           "\\`\\(https?\\)://\\(\\[[0-9a-fA-F:.]+\\]\\|[^/:?#@[:space:]]+\\)\\(?::\\([0-9]+\\)\\)?\\([/?#].*\\)?\\'"
           url)
      (let* ((scheme (downcase (match-string 1 url)))
             (host (match-string 2 url))
             (port (if (match-string 3 url)
                       (string-to-number (match-string 3 url))
                     (if (equal scheme "https") 443 80)))
             (rest (or (match-string 4 url) "/")))
        (when (and (zerostack--loopback-host-p host)
                   (<= 1 port 65535))
          (list scheme port rest))))))

(defun zerostack--open-remote-loopback-url (url)
  "Open loopback URL from the current session host through an SSH forward."
  (pcase-let ((`(,scheme ,port ,rest) (zerostack--remote-loopback-url url)))
    (zerostack--remote-forward
     zerostack--host port
     (lambda (local error)
       (if (not local)
           (message "Zerostack: %s" error)
         (zerostack--browse-local-url
          (format "%s://127.0.0.1:%d%s" scheme local rest)))))))

(defun zerostack--remote-link-url-external-p (path)
  "Return non-nil when `browse-url' would hand PATH to an external browser."
  (require 'browse-url)
  (let* ((encoded (mapconcat #'url-hexify-string
                             (split-string (string-trim-left path "/") "/")
                             "/"))
         (handler (browse-url-select-handler (concat "file:///" encoded))))
    (not (and handler
              (eq (get handler 'browse-url-browser-kind) 'internal)))))

(defun zerostack--remote-link-native-path (path base)
  "Return the absolute native PATH on the current session host.
A `~/' PATH is expanded on the remote host; other paths are resolved
against native directory BASE."
  (if (string-prefix-p "~/" path)
      (file-local-name
       (expand-file-name (concat (zerostack--prefix zerostack--host) path)))
    (expand-file-name path base)))

(defun zerostack--remote-link-local-file (host native)
  "Mount HOST through TRAMP's sshfs method and return NATIVE's local path."
  (require 'tramp-sshfs)
  (require 'tramp-fuse)
  (tramp-fuse-local-file-name (concat "/sshfs:" host ":" native)))

(defun zerostack--browse-remote-file (host native fragment)
  "Open NATIVE file on HOST in the local browser through an sshfs mount."
  (require 'browse-url)
  (let* ((local (zerostack--remote-link-local-file host native))
         (url (browse-url-file-url local)))
    (when (and (stringp fragment) (not (string-empty-p fragment)))
      (setq url (concat url "#" fragment)))
    (zerostack--browse-local-url url)))

(defun zerostack--parse-remote-file-link (url)
  "Parse a remote session file URL and return a plist.
The result has :path (native remote path), :line, and :fragment."
  (let* ((location (string-match
                    "\\(?:#L\\|:\\)\\([0-9]+\\)\\(?:[-:]L?[0-9]+\\)?\\'" url))
         (line (and location (string-to-number (match-string 1 url))))
         (url (if location (substring url 0 location) url))
         path fragment)
    (if (string-prefix-p "file:" url t)
        (let* ((parsed (url-generic-parse-url url))
               (host (url-host parsed))
               (filename (url-filename parsed)))
          (unless (and (equal (downcase (or (url-type parsed) "")) "file")
                       (stringp filename)
                       (string-prefix-p "/" filename)
                       (or (null host) (string-empty-p host)
                           (equal (downcase host) "localhost"))
                       (not (url-user parsed))
                       (not (url-password parsed))
                       (not (url-portspec parsed))
                       (not (string-match-p "?" filename)))
            (user-error "Not a file on this SSH host"))
          (setq path (decode-coding-string (url-unhex-string filename) 'utf-8)
                fragment (url-target parsed)))
      (let ((hash (string-match "#" url)))
        (if hash
            (setq path (substring url 0 hash)
                  fragment (substring url (1+ hash)))
          (setq path url)))
      (setq path (decode-coding-string (url-unhex-string path) 'utf-8)))
    (when (or (not (stringp path)) (string-empty-p path)
              (string-match-p "\0" path)
              (file-remote-p path)
              (string-prefix-p "//" path))
      (user-error "Invalid file link for %s" zerostack--host))
    (list :path path :line line :fragment fragment)))

(defun zerostack--open-remote-link (url)
  "Open a file link on the session host.  Never follow a different authority.
When `browse-url' would use an external browser for the file, mount the
host through TRAMP's sshfs method and open the mounted local path."
  (let* ((parsed (zerostack--parse-remote-file-link url))
         (path (plist-get parsed :path))
         (line (plist-get parsed :line))
         (fragment (plist-get parsed :fragment))
         (base (or zerostack--cwd (file-local-name default-directory)))
         (probe (if (string-prefix-p "~/" path) path (expand-file-name path base))))
    (if (zerostack--remote-link-url-external-p probe)
        (zerostack--browse-remote-file
         zerostack--host (zerostack--remote-link-native-path path base) fragment)
      (find-file (if (string-prefix-p "~/" path)
                     (concat (zerostack--prefix zerostack--host) path)
                   (zerostack--host-path zerostack--host probe)))
      (when line (goto-char (point-min)) (forward-line (1- line))))))

(defun zerostack-open-url-at-point (&optional event)
  "Open the Markdown URL at point or mouse EVENT."
  (interactive (list last-nonmenu-event))
  (when (eventp event)
    (posn-set-point (event-end event)))
  (if-let ((url (get-text-property (point) 'zerostack-url)))
      (if (string-prefix-p "zerostack-archive:" url)
          (zerostack-open-archive (substring url (length "zerostack-archive:")))
        (if (string-prefix-p "zerostack-session:" url)
            (let* ((payload (substring url (length "zerostack-session:")))
                   (parts (split-string payload "?workspace="))
                   (id (car parts))
                   (query-parts (and (cadr parts)
                                     (split-string (cadr parts) "&socket=")))
                   (workspace (and query-parts
                                   (url-unhex-string (car query-parts))))
                   (socket (and (cadr query-parts)
                                (url-unhex-string (cadr query-parts)))))
              (zerostack-board--open-session
               (list :type 'session :host zerostack--host
                     :id id
                     :title (format "subagent %s" (substring id 0 (min 8 (length id))))
                     :cwd workspace
                     :worktree-path workspace
                     :socket (and (not zerostack--host) socket (file-exists-p socket) socket))))
          (if (and zerostack--host (zerostack--remote-loopback-url url))
              (zerostack--open-remote-loopback-url url)
            (if (and zerostack--host
                     (or (string-prefix-p "file:" url t)
                         (not (string-match-p "\\`[[:alpha:]][[:alnum:]+.-]*:" url))
                         (string-match-p "\\`[^:/]+:[0-9]+\\'" url)))
                (zerostack--open-remote-link url)
              (let ((default-directory (if zerostack--host (expand-file-name "~" "/") default-directory)))
                (browse-url url))))))
    (zerostack--append-local-line "no URL at point" 'zs-error)))

(defun zerostack--make-artifact-region (start end artifact)
  "Make text between START and END open ARTIFACT."
  (when (< start end)
    (add-text-properties
     start end
     `(face ,(zerostack--artifact-region-face start)
	    mouse-face highlight
	    help-echo ,(format "Open artifact: %s" (plist-get artifact :path))
	    keymap ,zerostack-artifact-map
	    follow-link t
	    zerostack-artifact ,artifact))))

(defun zerostack--artifact-region-face (pos)
  "Return face for an artifact link at POS, preserving its base styling."
  (let ((face (get-text-property pos 'face)))
    (cond
     ((null face) 'zerostack-link-face)
     ((eq face 'zerostack-link-face) face)
     ((and (listp face) (memq 'zerostack-link-face face)) face)
     ((listp face) (cons 'zerostack-link-face face))
     (t (list 'zerostack-link-face face)))))

(defun zerostack--clear-render-caches ()
  "Clear metadata tied to the current rendered transcript."
  (when zerostack-html-controls-mode (zerostack-html-controls-mode -1))
  (when zerostack--plan-progress
    (setq zerostack--plan-progress nil)
    (zerostack--refresh-prompt))
  (setq zerostack--latest-plan nil)
  (remove-hook 'window-scroll-functions #'zerostack--plan-scroll t)
  (zerostack--html-stop-sizing)
  (dolist (row zerostack--html-rows)
    (ignore-errors (xwidget-webkit-goto-uri (cadr row) "about:blank")))
  (setq zerostack--html-rows nil zerostack--html-expanded nil)
  (when zerostack--activity-rows
    (maphash (lambda (_ markers)
               (mapc (lambda (marker) (set-marker marker nil)) markers))
             zerostack--activity-rows)
    (clrhash zerostack--activity-rows))
  (when zerostack--pending-activity-rows
    (clrhash zerostack--pending-activity-rows))
  (setq zerostack--artifacts nil)
  (when (hash-table-p zerostack--latex-items)
    (clrhash zerostack--latex-items))
  (mapc #'delete-overlay zerostack--latex-overlays)
  (setq zerostack--latex-overlays nil))

(defun zerostack--remember-artifact (artifact)
  "Remember ARTIFACT if non-nil."
  (when artifact
    (let ((path (plist-get artifact :path)))
      (unless (cl-find path zerostack--artifacts
                       :key (lambda (it) (plist-get it :path))
                       :test #'equal)
        (setq zerostack--artifacts (append zerostack--artifacts (list artifact)))))))

(defun zerostack--remember-latex (item)
  "Remember LaTeX ITEM metadata."
  (when-let ((id (plist-get item :id)))
    (puthash id item zerostack--latex-items)
    (zerostack--remember-artifact (plist-get item :artifact))
    (zerostack--remember-artifact (plist-get item :svg-artifact))))

(defun zerostack--handle-latex-preview-ready (items)
  "Install inline overlays for LaTeX ITEMS."
  (dolist (item items)
    (zerostack--remember-latex item)
    (zerostack--install-latex-overlay item)))

(defun zerostack--install-latex-overlay (item)
  "Create a clickable overlay for LaTeX ITEM."
  (let* ((start (zerostack--position-for-line-column
                 (plist-get item :line-start)
                 (plist-get item :col-start)))
         (end (zerostack--position-for-line-column
               (plist-get item :line-end)
               (plist-get item :col-end)))
         (artifact (plist-get item :artifact))
         (svg-path (plist-get (plist-get item :svg-artifact) :path)))
    (when (and start end (< start end))
      (let ((overlay (make-overlay start end nil nil t)))
        (overlay-put overlay 'zerostack-latex t)
        (overlay-put overlay 'face 'zerostack-latex-face)
        (overlay-put overlay 'mouse-face 'highlight)
        (overlay-put overlay 'help-echo
                     (if-let ((error (plist-get item :error)))
                         (format "LaTeX %s render failed: %s"
                                 (plist-get item :id) error)
                       (format "LaTeX %s: %s"
                               (plist-get item :id)
                               (plist-get artifact :path))))
        (overlay-put overlay 'keymap zerostack-artifact-map)
        (overlay-put overlay 'follow-link t)
        (overlay-put overlay 'zerostack-artifact artifact)
        (when-let* ((display (or (zerostack--latex-svg-display svg-path)
                                 (and zerostack-auctex-preview
                                      zerostack-auctex-fold
                                      (zerostack--latex-inline-display item)))))
          (overlay-put overlay 'display display))
        (push overlay zerostack--latex-overlays)))))

(defun zerostack--latex-svg-display (path &optional data)
  "Color a local dvisvgm preview from PATH or its cached image DATA."
  (when (and (not zerostack--host)
             (or data (and (stringp path) (not (file-remote-p path)) (file-readable-p path)))
             (image-type-available-p 'svg))
    (let ((ink (zerostack--face-hex 'zerostack-latex-face :foreground
                                    (if (eq (frame-parameter nil 'background-mode) 'dark)
                                        "#eeeeee" "#202020"))))
      (ignore-errors
        (with-temp-buffer
          (set-buffer-multibyte nil)
          (if data (insert data) (insert-file-contents-literally path))
          (goto-char (point-min))
          ;; SVG defaults to black, not the overlay's foreground.  Set only
          ;; the inherited fill, leaving explicit colors on children intact.
          (save-match-data
            (when (re-search-forward "<svg\\_>\\([^>]*\\)>" nil t)
              (goto-char (match-beginning 1))
              (if (re-search-forward "[[:space:]]fill\\s-*=\\s-*['\"]\\([^'\"]*\\)['\"]"
                                     (match-end 1) t)
                  (replace-match ink t t nil 1)
                (insert " fill=\"" ink "\""))
              (create-image (buffer-string) 'svg t :ascent 'center))))))))

(defun zerostack--refresh-latex-previews (&optional _theme)
  "Recolor existing equations in place after a theme change or client reload."
  (dolist (buffer (buffer-list))
    (with-current-buffer buffer
      (dolist (overlay zerostack--latex-overlays)
        (when-let* (((overlay-buffer overlay))
                    (image (overlay-get overlay 'display))
                    ((eq (car-safe image) 'image))
                    ((eq (plist-get (cdr image) :type) 'svg))
                    ;; Older clients used :file.  New previews retain :data
                    ;; even after the daemon deletes its temporary artifacts.
                    (updated (zerostack--latex-svg-display
                              (plist-get (cdr image) :file) (plist-get (cdr image) :data))))
          (overlay-put overlay 'display updated))))))

(add-hook 'enable-theme-functions #'zerostack--refresh-latex-previews)
(add-hook 'disable-theme-functions #'zerostack--refresh-latex-previews)
(zerostack--refresh-latex-previews)

(defun zerostack--position-for-line-column (line column)
  "Return buffer position for zero-based LINE and COLUMN, or nil."
  (when-let ((marker (nth line zerostack--line-markers)))
    (save-excursion
      (goto-char marker)
      (let ((line-end (line-end-position)))
        (min line-end (+ (point) (or column 0)))))))

(defun zerostack--latex-inline-display (item)
  "Return a folded inline display string for LaTeX ITEM, or nil."
  (when-let ((source (plist-get item :source)))
    (when (and (not (string-empty-p source))
               (require 'latex nil t)
               (require 'tex-fold nil t)
               (fboundp 'LaTeX-mode)
               (fboundp 'TeX-fold-mode)
               (fboundp 'TeX-fold-buffer)
               (fboundp 'TeX-fold-buffer-substring))
      (ignore-errors
        (with-temp-buffer
          (insert "\\documentclass{article}\n")
          (insert "\\usepackage{amsmath,amssymb}\n")
          (insert "\\begin{document}\n")
          (let ((start (point)))
            (insert source)
            (let ((end (point)))
              (insert "\n\\end{document}\n")
              (LaTeX-mode)
              (zerostack--enable-tex-fold)
              (let ((folded (string-trim
                             (replace-regexp-in-string
                              "[[:space:]]+" " "
                              (TeX-fold-buffer-substring start end)))))
                (unless (string-empty-p folded)
                  folded)))))))))

(defun zerostack--enable-tex-fold ()
  "Enable AUCTeX folding in the current temporary LaTeX buffer."
  (when (and (require 'tex-fold nil t)
             (fboundp 'TeX-fold-mode))
    (TeX-fold-mode 1)
    (when (fboundp 'TeX-fold-buffer)
      (ignore-errors
        (TeX-fold-buffer)))))

(defun zerostack-open-artifact-at-point (&optional event)
  "Open the artifact at point or mouse EVENT."
  (interactive (list last-nonmenu-event))
  (when (eventp event)
    (posn-set-point (event-end event)))
  (let ((artifact (or (get-text-property (point) 'zerostack-artifact)
                      (cl-some (lambda (overlay)
                                 (overlay-get overlay 'zerostack-artifact))
                               (overlays-at (point))))))
    (if artifact
        (zerostack--open-artifact artifact)
      (zerostack--append-local-line "no artifact at point" 'zs-error))))

(defun zerostack-open-last-artifact ()
  "Open the most recently advertised artifact."
  (interactive)
  (if-let ((artifact (car (last zerostack--artifacts))))
      (zerostack--open-artifact artifact)
    (zerostack--append-local-line "no artifacts yet" 'zs-error)))

(defun zerostack-open-last-latex-artifact ()
  "Open the most recently advertised LaTeX source artifact."
  (interactive)
  (let ((latex-artifacts
         (cl-remove-if-not
          (lambda (artifact)
            (eq (plist-get artifact :kind) 'latex-source))
          zerostack--artifacts)))
    (if-let ((artifact (car (last latex-artifacts))))
        (zerostack--open-artifact artifact)
      (zerostack--append-local-line "no LaTeX artifacts yet" 'zs-error))))

(defun zerostack--open-artifact (artifact)
  "Open ARTIFACT, enabling live reload only for live tool output.

A thinking artifact is plain reasoning text, so it opens as a file. Only
activity logs hold the sexp records `zerostack--open-activity' parses."
  (if (eq (plist-get artifact :kind) 'activity-log)
      (zerostack--open-activity (plist-get artifact :path))
    (find-file (zerostack--host-path zerostack--host (plist-get artifact :path)))
    (when (eq (plist-get artifact :kind) 'live-tool-output)
      (when (file-remote-p default-directory) (setq-local auto-revert-remote-files t))
      (cond
       ((fboundp 'auto-revert-tail-mode)
        (auto-revert-tail-mode 1))
       ((fboundp 'auto-revert-mode)
        (auto-revert-mode 1))))))

(defvar-local zerostack--activity-calls nil)

(defun zerostack--activity-details (button)
  (let* ((entry (button-get button 'zerostack-activity-entry))
         (buffer (get-buffer-create "*zerostack call details*")))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert (propertize (plist-get entry :summary) 'face 'zerostack-tool-face)
                "\n\n" (format "Call ID: %s\n\n" (plist-get entry :id))
                (or (plist-get entry :arguments) "No arguments available") "\n")
        (special-mode)
        (goto-char (point-min))))
    (pop-to-buffer buffer '((display-buffer-reuse-window display-buffer-pop-up-window)
                           (inhibit-same-window . t)))))

(defun zerostack--activity-render-call (entry)
  (let* ((markers (plist-get entry :markers))
         (end (and markers (cadr markers)))
         (status (plist-get entry :status))
         (artifact (plist-get entry :artifact))
         (style (pcase status
                  ('complete '("✓" . success))
                  ('failed '("✗ failed" . zerostack-error-face))
                  ('interrupted '("✗ interrupted" . zerostack-error-face))
                  ('unknown '("? unknown" . zerostack-muted-face))
                  (_ '("⟳" . zerostack-muted-face))))
         (duration (plist-get entry :duration-ms))
         (inhibit-read-only t))
    (save-excursion
      (goto-char (if markers (car markers) (point-max)))
      (let ((start (point)))
        (insert (if (eq (plist-get artifact :kind) 'thinking)
                    (propertize "◇ " 'face 'zerostack-muted-face)
                  (propertize (concat (car style) " ") 'face (cdr style))))
        (if artifact
            ;; A thinking entry points at its reasoning text, so the name itself
            ;; opens the buffer that holds it.
            (let ((label-start (point)))
              (insert (propertize (plist-get entry :summary) 'face 'zerostack-tool-face))
              (zerostack--make-artifact-region label-start (point) artifact))
          (insert (propertize (plist-get entry :summary) 'face 'zerostack-tool-face)))
        (when (and duration (> duration 0))
          (insert (propertize (if (< duration 1000) (format " [%dms]" duration)
                               (format " [%.1fs]" (/ duration 1000.0)))
                              'face 'zerostack-muted-face)))
        (dolist (line (plist-get entry :lines))
          (when-let ((artifact (plist-get line :artifact)))
            (insert " ")
            (let ((link-start (point)))
              (insert (pcase (plist-get artifact :kind)
                        ('live-tool-output "[live]")
                        ('tool-output "[output]")
                        ('display-artifact "[diff]")
                        (_ "[file]")))
              (zerostack--make-artifact-region link-start (point) artifact))))
        (when (plist-get entry :lines)
          (insert " ")
          (insert-text-button "[details]" 'action #'zerostack--activity-details
                              'zerostack-activity-entry entry 'follow-link t))
        (insert "\n")
        (when end (delete-region (point) end))
        (when markers (mapc (lambda (marker) (set-marker marker nil)) markers))
        (plist-put entry :markers (list (copy-marker start nil) (copy-marker (point) nil)))))))
(define-derived-mode zerostack-activity-mode special-mode "ZS Activity"
  "On-demand tool activity.  Press g to append newly available records."
  (setq-local truncate-lines t)
  (define-key zerostack-activity-mode-map (kbd "g") #'zerostack-activity-refresh))

(defun zerostack--activity-buffer-name (path)
  (format "*zerostack activity: %s*" (abbreviate-file-name path)))

(defun zerostack--open-activity (path)
  "Display the activity log at PATH without changing the chat window."
  (when (file-remote-p path)
    (user-error "Activity logs must use a native path"))
  (let* ((host zerostack--host)
         (cwd zerostack--cwd)
         (file (zerostack--host-path host path))
         (buffer (get-buffer-create (zerostack--activity-buffer-name file))))
    (with-current-buffer buffer
      (unless (derived-mode-p 'zerostack-activity-mode)
        (zerostack-activity-mode)
        (setq-local zerostack--host host)
        (setq-local zerostack--cwd cwd)
        (when cwd (setq-local default-directory (zerostack--host-path host cwd)))
        (setq zerostack--activity-path file))
      (zerostack-activity-refresh))
    (pop-to-buffer buffer '((display-buffer-reuse-window display-buffer-pop-up-window)
                           (inhibit-same-window . t)))))

(defun zerostack--activity-legacy-record (lines)
  (let ((args (plist-get (cadr lines) :text))
        (header (plist-get (car lines) :text)))
    (cond
     ((and args (string-match "^  args (\\([^)]*\\)): \\(.*\\)$" args))
      (list :id (match-string 1 args) :arguments (match-string 2 args)
            :summary (string-remove-prefix "◈ " header)))
     ((and header
           (string-match "^  .* · \\(✓ complete\\|✗ failed\\|✗ interrupted\\|◈ outcome unknown\\) (\\([^)]*\\))$" header))
      (list :id (match-string 2 header)
            :status (cdr (assoc (match-string 1 header)
                                '(("✓ complete" . complete) ("✗ failed" . failed)
                                  ("✗ interrupted" . interrupted) ("◈ outcome unknown" . unknown))))
            :lines (cdr lines)
            :duration-ms
            (cl-loop for line in (cdr lines)
                     for text = (plist-get line :text)
                     when (string-match "\\[\\([0-9.]+\\)\\(ms\\|s\\)\\]" text)
                     return (round (* (string-to-number (match-string 1 text))
                                      (if (equal (match-string 2 text) "s") 1000 1))))))
     ((eq (plist-get (plist-get (car lines) :artifact) :kind) 'live-tool-output)
      (let ((pending (cl-loop for entry being the hash-values of zerostack--activity-calls
                              when (and (not (plist-get entry :status))
                                        (string-match-p "\\`\\(bash\\|shell\\) " (plist-get entry :summary)))
                              collect entry)))
        (when (= (length pending) 1)
          (list :id (plist-get (car pending) :id) :lines lines)))))))

(defun zerostack--activity-apply-record (record)
  (unless (proper-list-p record) (user-error "Invalid activity record"))
  (let* ((structured (keywordp (car-safe record)))
         (lines (if structured (plist-get record :lines) record))
         (entry-record nil))
    (unless (and (proper-list-p record) (proper-list-p lines)
                 (cl-every (lambda (line)
                             (and (proper-list-p line) (stringp (plist-get line :text)))) lines)
                 (or (not structured)
                     (and (or (stringp (plist-get record :id))
                              (plist-member record :interrupted))
                          (memq (plist-get record :status) '(nil complete failed interrupted unknown))
                          (or (not (plist-member record :summary)) (stringp (plist-get record :summary)))
                          (or (not (plist-member record :arguments)) (stringp (plist-get record :arguments)))
                          (or (not (plist-member record :duration-ms))
                              (natnump (plist-get record :duration-ms)))
                          (proper-list-p (plist-get record :interrupted))
                          (cl-every #'stringp (plist-get record :interrupted))
                          (or (not (plist-member record :artifact))
                              (and (listp (plist-get record :artifact))
                                   (stringp (plist-get (plist-get record :artifact) :path)))))))
      (user-error "Invalid activity record"))
    (setq entry-record (if structured record (zerostack--activity-legacy-record lines)))
    (cond
     ((plist-member entry-record :interrupted)
      (dolist (id (plist-get entry-record :interrupted))
        (zerostack--activity-apply-record (list :id id :status 'interrupted))))
     (entry-record
      (let* ((id (plist-get entry-record :id))
             (entry (or (gethash id zerostack--activity-calls) (list :id id :summary "tool"))))
        (while entry-record
          (setq entry (plist-put entry (pop entry-record) (pop entry-record))))
        (puthash id (zerostack--activity-render-call entry) zerostack--activity-calls)))
     (t (dolist (line lines) (zerostack--insert-wire-line line t))))))

(defun zerostack-activity-refresh ()
  "Read new activity records and update only their call rows."
  (interactive)
  (unless zerostack--activity-path
    (user-error "No activity log for this buffer"))
  (unless (hash-table-p zerostack--activity-calls)
    (setq zerostack--activity-calls (make-hash-table :test 'equal)
          zerostack--activity-offset 0)
    (let ((inhibit-read-only t)) (erase-buffer)))
  ;; `read-circle' is a constant on Emacs 31, so it cannot be let-bound. The
  ;; records never use reader labels, and a rendered entry points back at the
  ;; buffer that holds it, so printing must keep its circle notation available.
  (let ((target (current-buffer))
        (path zerostack--activity-path)
        (offset zerostack--activity-offset)
        (coding-system-for-read 'utf-8-unix))
    (with-temp-buffer
      (insert-file-contents path nil offset)
      (goto-char (point-min))
      (let ((done nil))
        (while (not done)
          (skip-chars-forward " \t\r\n")
          (if (eobp)
              (setq done t)
            (condition-case nil
                (let* ((record (read (current-buffer)))
                       (next (+ offset (1- (position-bytes (point))))))
                  (with-current-buffer target
                    (let ((inhibit-read-only t))
                      (save-excursion
                        (goto-char (point-max))
                        (zerostack--activity-apply-record record)))
                    (setq zerostack--activity-offset next)
                    (set-buffer-modified-p nil)))
              (end-of-file (setq done t)))))))))
(defun zerostack--append-local-line (text face)
  "Record local TEXT as single-line prompt status.

FACE is accepted for compatibility with older call sites; local notices are not
inserted into the transcript."
  (ignore face)
  (zerostack--set-notice text))

(defun zerostack--ensure-prompt ()
  "Ensure the input prompt exists in the current buffer."
  (unless (and (markerp zerostack--notice-start-marker)
               (markerp zerostack--prompt-start-marker)
               (markerp zerostack--input-marker)
               (markerp zerostack--controls-start-marker)
               (marker-position zerostack--notice-start-marker)
               (marker-position zerostack--prompt-start-marker)
               (marker-position zerostack--input-marker)
               (marker-position zerostack--controls-start-marker))
    (zerostack--without-undo
      (let ((inhibit-read-only t))
        (erase-buffer)
        (setq zerostack--notice-start-marker (copy-marker (point-max) nil))
        (setq zerostack--prompt-start-marker (copy-marker (point-max) nil))
        (set-marker-insertion-type zerostack--notice-start-marker nil)
        (goto-char zerostack--prompt-start-marker)
        (zerostack--insert-prompt-text)
        (set-marker-insertion-type zerostack--prompt-start-marker t)
        (setq zerostack--input-marker (copy-marker (point) nil))
        (setq zerostack--controls-start-marker (copy-marker (point) t))))))

(defun zerostack--insert-prompt-text ()
  "Insert the current prompt text at point."
  (when zerostack--plan-progress
    (insert (propertize zerostack--plan-progress 'read-only t 'rear-nonsticky t
                        'face 'zerostack-link-face 'mouse-face 'highlight
                        'keymap (let ((map (make-sparse-keymap)))
                                  (define-key map (kbd "RET") #'zerostack--plan-jump)
                                  (define-key map (kbd "<mouse-1>") #'zerostack--plan-jump)
                                  map))))
  (when zerostack--questions (zerostack--insert-question))
  (let ((prefix (if zerostack--questions "" (zerostack--prompt-prefix))))
    (when (not (string-empty-p prefix))
      (insert (propertize (format "%s | " prefix)
                          'face 'zerostack-muted-face
                          'read-only t
                          'front-sticky t
                          'rear-nonsticky t))))
  (insert (propertize (cond
                       (zerostack--questions "zs answer> ")
                       ((zerostack--pending-permissions-p)
                        "zs waiting for permission> ")
                       ((and zerostack--loop-active zerostack--thinking)
                        "zs loop thinking> ")
                       (zerostack--loop-active
                        "zs loop> ")
                       (zerostack--thinking
                        "zs thinking> ")
                       (t
                        zerostack-prompt))
                      'face 'zerostack-prompt-face
                      'read-only t
                      'front-sticky t
                      'rear-nonsticky t)))

(defun zerostack--prompt-prefix ()
  "Return prompt metadata prefix."
  (string-join
   (delq nil
         (list zerostack--notice
               zerostack--status
               (zerostack--memory-status-text)
               (and zerostack--fast-mode-available zerostack--fast-mode
                    "fast (requested)")
               (and zerostack--reasoning-effort-supported zerostack--reasoning-effort
                    (format "reasoning:%s" zerostack--reasoning-effort))
               (and zerostack--thinking-level
                    (format "thinking:%s" zerostack--thinking-level))
               (and (numberp zerostack--reasoning-tokens)
                    (> zerostack--reasoning-tokens 0)
                    (format "thinking:%s" (zerostack--format-token-count zerostack--reasoning-tokens)))
               zerostack--model
               (and zerostack--subagent-model
                    (format "subagent:%s" zerostack--subagent-model))
               (zerostack--format-token-usage zerostack--tokens zerostack--context-window)))
   " | "))

(defun zerostack--set-status (text)
  "Set durable single-line prompt status TEXT without adding transcript lines."
  (setq zerostack--status (and text (zerostack--status-text text)))
  (when text
    (message "%s" zerostack--status))
  (zerostack--refresh-prompt-if-ready))

(defun zerostack--refresh-prompt-if-ready ()
  "Refresh the prompt line when the buffer has one."
  (when (and (markerp zerostack--prompt-start-marker)
             (markerp zerostack--input-marker)
             (marker-position zerostack--prompt-start-marker)
             (marker-position zerostack--input-marker))
    (zerostack--refresh-prompt)))

(defun zerostack--memory-status-text ()
  "Return the in-flight Hindsight work shown in the prompt status line."
  (when zerostack--memory-activity
    (format "hindsight %s"
            (string-join
             (mapcar (lambda (entry)
                       (format "%s %ds" (car entry)
                               (max 0 (floor (- (float-time) (cdr entry))))))
                     zerostack--memory-activity)
             ", "))))

(defun zerostack--memory-start-timer ()
  "Refresh the elapsed Hindsight time once a second for this buffer."
  (let (timer)
    (setq timer
          (run-at-time
           1 1
           (lambda (buffer)
             (if (not (buffer-live-p buffer))
                 (cancel-timer timer)
               (with-current-buffer buffer
                 (if zerostack--memory-activity
                     (zerostack--refresh-prompt-if-ready)
                   (cancel-timer timer)
                   (setq zerostack--memory-timer nil)))))
           (current-buffer)))
    (setq zerostack--memory-timer timer)))

(defun zerostack--apply-memory-activity (labels)
  "Show Hindsight operations LABELS in the prompt status line.

Each label keeps its start time across updates, so the elapsed seconds do
not restart when a second operation joins the first."
  (let ((now (float-time))
        (previous zerostack--memory-activity))
    (setq zerostack--memory-activity
          (delq nil
                (mapcar (lambda (label)
                          (let ((label (format "%s" label)))
                            (unless (string-empty-p label)
                              (or (assoc label previous) (cons label now)))))
                        labels)))
    (if zerostack--memory-activity
        (unless (timerp zerostack--memory-timer)
          (zerostack--memory-start-timer))
      (when zerostack--memory-timer
        (cancel-timer zerostack--memory-timer)
        (setq zerostack--memory-timer nil)))
    (zerostack--refresh-prompt-if-ready)))

(defun zerostack--set-notice (text)
  "Set transient single-line prompt notice TEXT without adding transcript lines."
  (when zerostack--notice-timer
    (cancel-timer zerostack--notice-timer)
    (setq zerostack--notice-timer nil))
  (setq zerostack--notice (and text (zerostack--status-text text)))
  (setq zerostack--last-notice zerostack--notice)
  (when text
    (message "%s" zerostack--notice)
    (let ((buffer (current-buffer))
          (notice zerostack--notice))
      (setq zerostack--notice-timer
            (run-at-time
             zerostack-notice-timeout nil
             (lambda (buffer notice)
               (when (buffer-live-p buffer)
                 (with-current-buffer buffer
                   (when (equal zerostack--notice notice)
                     (setq zerostack--notice nil)
                     (setq zerostack--notice-timer nil)
                     (when (and (markerp zerostack--prompt-start-marker)
                                (markerp zerostack--input-marker)
                                (marker-position zerostack--prompt-start-marker)
                                (marker-position zerostack--input-marker))
                       (zerostack--refresh-prompt))))))
             buffer notice))))
  (when (and (markerp zerostack--prompt-start-marker)
             (markerp zerostack--input-marker)
             (marker-position zerostack--prompt-start-marker)
             (marker-position zerostack--input-marker))
    (zerostack--refresh-prompt)))

(defun zerostack--status-text (text)
  "Return TEXT normalized for the single prompt status line."
  (let ((one-line (string-trim
                   (replace-regexp-in-string "[[:space:]]+" " " text))))
    (if (> (length one-line) 140)
        (concat (substring one-line 0 137) "...")
      one-line)))

(defun zerostack--set-thinking (thinking)
  "Set whether the input prompt should indicate THINKING."
  (zerostack--ensure-prompt)
  (when (and thinking zerostack--ready-notify-timer)
    (cancel-timer zerostack--ready-notify-timer)
    (setq zerostack--ready-notify-timer nil))
  (unless (eq zerostack--thinking thinking)
    (let ((became-ready (and zerostack--thinking (not thinking))))
      (setq zerostack--thinking thinking)
      (zerostack--refresh-prompt)
      (when became-ready
        (zerostack--schedule-ready-notify)))))

(defun zerostack--schedule-ready-notify ()
  "Notify ready shortly after completion unless another turn starts."
  (when zerostack--ready-notify-timer
    (cancel-timer zerostack--ready-notify-timer))
  (let ((buffer (current-buffer)))
    (setq zerostack--ready-notify-timer
          (run-at-time
           0.2 nil
           (lambda (buffer)
             (when (buffer-live-p buffer)
               (with-current-buffer buffer
                 (setq zerostack--ready-notify-timer nil)
                 (unless zerostack--thinking
                   (zerostack--notify-ready)))))
           buffer))))

(defun zerostack--notify-ready ()
  "Send a desktop notification that this session is ready for input."
  (zerostack--notify-needs-input "ready"))

(defun zerostack--send-notification (summary body)
  "Send one desktop notification with SUMMARY and BODY.
Do nothing when `notify-send' is not installed."
  (when (executable-find "notify-send")
    (start-process "zerostack-notify" nil "notify-send" summary body)))

(defun zerostack--notify-needs-input (reason)
  "Send a desktop notification that this session needs input for REASON."
  (when zerostack-notify-on-ready
    (let ((title (or zerostack--session-title "zerostack")))
      (funcall zerostack-notify-function
               "zerostack"
               (format "%s needs input: %s" title reason)))))

(defun zerostack--refresh-prompt ()
  "Refresh prompt text while preserving current input."
  (zerostack--without-undo
    (let* ((start (marker-position zerostack--prompt-start-marker))
           (input-start (marker-position zerostack--input-marker))
           (input-end (marker-position zerostack--controls-start-marker))
           (saved-point (copy-marker (point) nil))
           (input-offset (and (>= (point) input-start)
                              (<= (point) input-end)
                              (- (point) input-start)))
           (inhibit-read-only t))
      (unwind-protect
          (progn
            (set-marker-insertion-type zerostack--prompt-start-marker nil)
            (delete-region start input-start)
            (set-marker zerostack--prompt-start-marker start)
            (goto-char start)
            (zerostack--insert-prompt-text)
            (set-marker zerostack--input-marker (point))
            (set-marker-insertion-type zerostack--prompt-start-marker t)
            (if input-offset
                (goto-char (min (marker-position zerostack--controls-start-marker)
                                (+ (marker-position zerostack--input-marker)
                                   input-offset)))
              (goto-char saved-point)))
        (set-marker saved-point nil)))))

(defun zerostack--goto-line-column (line column)
  "Move point to LINE and COLUMN, clamped to the current buffer."
  (goto-char (point-min))
  (forward-line (max 0 (1- line)))
  (move-to-column column))

(defun zerostack--clear-input ()
  "Delete current user input."
  (zerostack--without-undo
    (let ((inhibit-read-only t))
      (delete-region (marker-position zerostack--input-marker)
                     (marker-position zerostack--controls-start-marker))
      (goto-char (marker-position zerostack--controls-start-marker)))))

(defun zerostack--insert-input (text)
  "Insert TEXT at the prompt input area."
  (zerostack--ensure-prompt)
  (zerostack--without-undo
    (let ((inhibit-read-only t))
      (goto-char (marker-position zerostack--controls-start-marker))
      (when (> (point) (marker-position zerostack--input-marker))
        (unless (looking-back "[[:space:]]" (max (point-min) (1- (point))))
          (insert " ")))
      (insert text))))

(defun zerostack--discover-skills ()
  "Return discovered skills as plists for dynamic command selection."
  (let ((seen (make-hash-table :test 'equal))
        skills)
    (dolist (dir (zerostack--skill-search-dirs))
      (dolist (skill (zerostack--skills-in-dir dir))
        (let ((name (plist-get skill :name)))
          (unless (gethash name seen)
            (puthash name t seen)
            (push skill skills)))))
    (nreverse skills)))

(defun zerostack--skill-search-dirs ()
  "Return skill search roots for the current session/worktree."
  (let (dirs)
    (dolist (rel zerostack--home-skill-dirs)
      (push (expand-file-name rel (concat (zerostack--prefix zerostack--host) "~/")) dirs))
    (when-let* ((config (and (not zerostack--host) (getenv "ZS_CONFIG_DIR"))))
      (push (expand-file-name "agent/skills" config) dirs))
    (dolist (start (zerostack--skill-start-dirs))
      (dolist (ancestor (zerostack--project-ancestors start))
        (dolist (rel zerostack--project-skill-dirs)
          (push (expand-file-name rel ancestor) dirs))))
    (delete-dups (nreverse dirs))))

(defun zerostack--skill-start-dirs ()
  "Return candidate directories that may identify the current worktree."
  (let (dirs)
    (dolist (dir (if zerostack--host (list default-directory)
                   (list zerostack--worktree-dir zerostack--cwd default-directory)))
      (when (and (stringp dir) (not (string-empty-p dir)))
        (push (file-name-as-directory (expand-file-name dir)) dirs)))
    (delete-dups (nreverse dirs))))

(defun zerostack--project-ancestors (&optional start-dir)
  "Return ancestors for START-DIR up to its Git root."
  (let* ((start (file-name-as-directory
                 (expand-file-name (or start-dir
                                       zerostack--worktree-dir
                                       zerostack--cwd
                                       default-directory))))
         (git-root (locate-dominating-file start ".git"))
         (stop (file-name-as-directory (expand-file-name (or git-root start))))
         (current start)
         ancestors done)
    (while (and current (not done))
      (push current ancestors)
      (if (equal (file-truename current) (file-truename stop))
          (setq done t)
        (let ((parent (file-name-directory (directory-file-name current))))
          (if (or (null parent) (equal parent current))
              (setq done t)
            (setq current (file-name-as-directory parent))))))
    (nreverse ancestors)))

(defun zerostack--skills-in-dir (dir)
  "Return skills discovered recursively under DIR."
  (cond
   ((not (file-directory-p dir)) nil)
   ((file-readable-p (expand-file-name "SKILL.md" dir))
    (let ((skill (zerostack--read-skill-file (expand-file-name "SKILL.md" dir))))
      (and skill (list skill))))
   (t
    (let (skills)
      (dolist (entry (sort (directory-files dir t directory-files-no-dot-files-regexp)
                           #'string<))
        (when (and (file-directory-p entry)
                   (not (member (file-name-nondirectory entry) '("node_modules")))
                   (not (string-prefix-p "." (file-name-nondirectory entry))))
          (setq skills (append skills (zerostack--skills-in-dir entry)))))
      skills))))

(defun zerostack--read-skill-file (file)
  "Read one SKILL.md FILE and return a skill plist, or nil."
  (let* ((frontmatter (zerostack--skill-frontmatter file))
         (description (cdr (assoc "description" frontmatter))))
    (when (and description (not (string-empty-p description)))
      (list :name (or (cdr (assoc "name" frontmatter))
                      (file-name-nondirectory
                       (directory-file-name (file-name-directory file))))
            :description description
            :path file
            :disabled (member (downcase (or (cdr (assoc "disable-model-invocation" frontmatter)) ""))
                              '("true" "yes" "1"))))))

(defun zerostack--skill-frontmatter (file)
  "Return simple YAML frontmatter alist from FILE."
  (with-temp-buffer
    (insert-file-contents file nil 0 4096)
    (goto-char (point-min))
    (when (looking-at "---[ \t]*\n")
      (let ((start (match-end 0))
            fields)
        (goto-char start)
        (when (re-search-forward "^---[ \t]*$" nil t)
          (save-restriction
            (narrow-to-region start (match-beginning 0))
            (goto-char (point-min))
            (while (re-search-forward "^\\([^:#\n]+\\):[ \t]*\\(.*\\)$" nil t)
              (push (cons (downcase (string-trim (match-string 1)))
                          (zerostack--strip-yaml-quotes
                           (string-trim (match-string 2))))
                    fields))))
        (nreverse fields)))))

(defun zerostack--strip-yaml-quotes (value)
  "Strip simple surrounding YAML quotes from VALUE."
  (if (and (>= (length value) 2)
           (let ((first (aref value 0))
                 (last (aref value (1- (length value)))))
             (or (and (= first ?\") (= last ?\"))
                 (and (= first ?') (= last ?')))))
      (substring value 1 -1)
    value))

(defun zerostack--face (wire-face)
  "Return Emacs face for WIRE-FACE."
  (or (cdr (assq wire-face zerostack--face-map))
      'zerostack-normal-face))

(defconst zerostack--home-skill-dirs
  '(".config/opencode/skills"
    ".opencode/skills"
    ".claude/skills"
    ".pi/agent/skills"
    ".agents/skills")
  "Home-relative skill directories offered by the command menu.")

(defconst zerostack--project-skill-dirs
  '(".opencode/skills"
    ".claude/skills"
    ".pi/skills"
    ".agents/skills")
  "Project-relative skill directories offered by the command menu.")

(provide 'zerostack)

;;; zerostack.el ends here
