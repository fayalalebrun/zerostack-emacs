;;; zerostack-test.el --- Tests for zerostack.el -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-only

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'zerostack)

;; Keep tests from reading or writing the user's persisted board folds.
(setq zerostack-board-folds-file 'none)

(ert-deftest zerostack-copy-after-client-reload ()
  (with-temp-buffer
    (zerostack-mode)
    (kill-local-variable 'filter-buffer-substring-function)
    (let ((inhibit-read-only t) (start (point)))
      (zerostack--insert-wire-line '(:text "old " :soft-wrap t))
      (zerostack--insert-wire-line '(:text "session"))
      (should (equal (filter-buffer-substring start (point)) "old \nsession\n"))
      (zerostack--refresh-copy-filters)
      (should (equal (filter-buffer-substring start (point)) "old session\n")))))

(ert-deftest zerostack-copy-omits-only-server-wraps ()
  (dolist (mode '(zerostack-mode zerostack-archive-mode))
    (with-temp-buffer
      (funcall mode)
      (let ((inhibit-read-only t) kill-ring kill-ring-yank-pointer)
        (erase-buffer)
        (dolist (line '((:text "one " :soft-wrap t)
                        (:spans ((:text "tw")) :soft-wrap t)
                        (:text "o") (:text "") (:text "  code")))
          (zerostack--insert-wire-line line))
        (kill-ring-save (point-min) (point-max))
        (should (equal (current-kill 0) "one two\n\n  code\n"))
        (should (equal (filter-buffer-substring 9 3) "e tw"))
        (should (equal (buffer-string) "one \ntw\no\n\n  code\n"))))))

(defvar zerostack-test-notifications nil
  "Desktop notifications recorded by the test stub, newest first.")

(defun zerostack-test--record-notification (summary body)
  "Record desktop notification SUMMARY and BODY instead of sending it."
  (push (list summary body) zerostack-test-notifications))

;; No test may run the real `notify-send'.
(setq zerostack-notify-function #'zerostack-test--record-notification)

(ert-deftest zerostack-test-fork-sends-one-request-without-changing-source ()
  (zerostack-test--with-buffer
   (let ((zerostack--session "source-session") sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack-fork)
     (let ((forms (zerostack-test--sent-forms (copy-sequence sent))))
       (should (= (length forms) 1))
       (should (eq (caar forms) 'fork))
       (should (integerp (plist-get (cdar forms) :request))))
     (should (equal zerostack--session "source-session")))))

(ert-deftest zerostack-test-fork-response-launches-independent-buffer-and-restores-filter-context ()
  (zerostack-test--with-buffer
   (let ((source (current-buffer))
         (fork (generate-new-buffer " *zerostack-fork-test*"))
         (zerostack--session "source-session")
         launched)
     (unwind-protect
         (cl-letf (((symbol-function 'zerostack)
                    (lambda (&rest args)
                      (setq launched args)
                      (set-buffer fork)
                      fork)))
           (zerostack--handle-ok '(:request 1 :fork-session "fork-session"
                                  :fork-title "Conversation (fork)" :fork-cwd "/project/"))
           (should (eq (current-buffer) source))
           (should (equal launched '(("--session" "fork-session") "Conversation (fork)"
                                     "/project/" nil "fork-session")))
           (should (equal zerostack--session "source-session")))
       (kill-buffer fork)))))

(ert-deftest zerostack-test-model-discovery-failure-keeps-manual-entry ()
  (cl-letf (((symbol-function 'zerostack--config-lines)
             (lambda (&rest _) (user-error "Provider listing unavailable")))
            ((symbol-function 'completing-read)
             (lambda (_prompt collection &optional _predicate require-match &rest _)
               (should-not collection)
               (should-not require-match)
               "manual-model")))
    (should (equal (zerostack--read-model "gateway" "old-model") "manual-model"))))

(ert-deftest zerostack-test-model-discovery-uses-provider-cli-results ()
  (cl-letf (((symbol-function 'zerostack--config-lines)
             (lambda (&rest args)
               (should (equal args '("models" "gateway")))
               '("live-model"))))
    (should (equal (zerostack--model-choices "gateway") '("live-model")))))

(ert-deftest zerostack-test-patch-artifact-selects-diff-mode-from-extension ()
  (let ((path (make-temp-file "zerostack-patch-" nil ".patch"))
        buffer)
    (unwind-protect
        (progn
          (with-temp-file path
            (insert "--- a/main.rs\n+++ b/main.rs\n@@ -1 +1 @@\n-old\n+new\n"))
          (save-window-excursion
            (zerostack--open-artifact
             (list :kind 'display-artifact :path path :mime "text/x-diff"))
            (setq buffer (current-buffer))
            (should (eq major-mode 'diff-mode))))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file path))))

(ert-deftest zerostack-test-archive-keeps-transcript-width-and-display-state ()
  (let ((zerostack--cols 72)
        (zerostack--cwd temporary-file-directory)
        buffer)
    (unwind-protect
        (cl-letf (((symbol-function 'call-process)
                   (lambda (_program _in _destination _display &rest args)
                     (should (equal args '("--emacs-archive" "/tmp/width-test.json"
                                           "--emacs-archive-cols" "72")))
                     (insert "((:text \"answer\" :face zs-normal))")
                     0))
                  ((symbol-function 'pop-to-buffer)
                   (lambda (value &rest _) (setq buffer value))))
          (zerostack-open-archive "/tmp/width-test.json")
          (with-current-buffer buffer
            (should (= zerostack--cols 72))
            (should (equal default-directory temporary-file-directory))
            (should (hash-table-p zerostack--latex-items))
            (should buffer-read-only)
            (should-not truncate-lines)))
      (when (buffer-live-p buffer) (kill-buffer buffer)))))

(ert-deftest zerostack-test-missing-compaction-archive-reports-error ()
  (cl-letf (((symbol-function 'call-process)
             (lambda (&rest _)
               (insert "archive does not exist")
               1))
            ((symbol-function 'pop-to-buffer)
             (lambda (&rest _) (ert-fail "Must not open a buffer on failure"))))
    (should-error (zerostack-open-archive "/missing.json") :type 'user-error)))

(ert-deftest zerostack-test-compaction-archive-is-read-only-and-recursive ()
  (let (opened buffer)
    (unwind-protect
        (cl-letf (((symbol-function 'call-process)
                   (lambda (_program _in _destination _display &rest args)
                     (should (equal args (list "--emacs-archive" "/tmp/0002-test.json"
                                               "--emacs-archive-cols" (number-to-string zerostack-default-cols))))
                     (insert "((:text \"Previous session before compaction\" :face zs-link :spans ((:text \"Previous session before compaction\" :face zs-link :url \"zerostack-archive:/tmp/0001-test.json\"))) (:text \"old reply\" :face zs-normal))")
                     0))
                  ((symbol-function 'pop-to-buffer)
                   (lambda (value &rest _) (setq buffer value))))
          (zerostack-open-archive "/tmp/0002-test.json")
          (with-current-buffer buffer
            (should buffer-read-only)
            (should (derived-mode-p 'zerostack-archive-mode))
            (should-not (get-buffer-process buffer))
            (should (string-match-p "old reply" (buffer-string)))
            (cl-letf (((symbol-function 'zerostack-open-archive)
                       (lambda (path) (setq opened path))))
              (goto-char (point-min))
              (zerostack-open-url-at-point)
              (should (equal opened "/tmp/0001-test.json")))))
      (when (buffer-live-p buffer) (kill-buffer buffer)))))

(ert-deftest zerostack-test-client-delegates-daemon-launch-to-rust ()
  (with-temp-buffer
    (let ((process-environment '("TEST_SECRET=private-value" "PATH=/bin"))
          command stderr log-file)
      (unwind-protect
          (cl-letf (((symbol-function 'executable-find)
                     (lambda (name) (concat "/bin/" name)))
                    ((symbol-function 'make-process)
                     (lambda (&rest options)
                       (setq command (plist-get options :command)
                             stderr (plist-get options :stderr))
                       'launcher))
                    ((symbol-function 'process-put)
                     (lambda (_ key value)
                       (when (eq key 'zerostack-log-file) (setq log-file value))))
                    ((symbol-function 'run-at-time) (lambda (&rest _) nil)))
            (zerostack--start-server '("--model" "$literal model"))
            (should (equal command (list zerostack-command "--emacs-launch" "--model" "$literal model")))
            (should-not (member "private-value" command)))
        (when (buffer-live-p stderr) (kill-buffer stderr))
        (when log-file (delete-file log-file))))))

(ert-deftest zerostack-test-default-reasoning-effort-for-new-sessions ()
  (let (buffers launched)
    (unwind-protect
        (cl-letf (((symbol-function 'zerostack--start-server)
                   (lambda (args) (setq launched args)))
                  ((symbol-function 'pop-to-buffer) #'ignore))
          (dolist (case '((nil ("--model" "model") ("--model" "model"))
                          ("high" nil ("--reasoning-effort" "high"))
                          ("high" ("--reasoning-effort" "low") ("--reasoning-effort" "low"))
                          ("high" ("--reasoning-effort=low") ("--reasoning-effort=low"))
                          ("high" ("--session=old") ("--session=old"))
                          ("high" ("--session" "old") ("--session" "old"))
                          ("high" ("-c") ("-c"))
                          ("high" ("--resume") ("--resume"))
                          ("high" ("--" "--reasoning-effort=low")
                           ("--reasoning-effort" "high" "--" "--reasoning-effort=low"))))
            (pcase-let ((`(,zerostack-default-reasoning-effort ,args ,expected) case))
              (push (zerostack args) buffers)
              (should (equal launched expected)))))
      (mapc #'kill-buffer buffers))))
(ert-deftest zerostack-test-restart-idle-includes-detached-legacy-and-deduplicates ()
  (let (restarted)
    (cl-letf (((symbol-function 'zerostack-board--fetch)
               (lambda ()
                 '(zerostack-board :loose-workspaces
                   ((:sessions ((:id "idle" :alive t :activity "idle")
                                (:id "legacy" :alive t)
                                (:id "busy" :alive t :activity "running")
                                (:id "permission" :alive t :activity "waiting-permission")
                                (:id "dead" :alive nil)
                                (:id "idle" :alive t :activity "idle")))))))
              ((symbol-function 'zerostack--find-chat-buffer) (lambda (&rest _) nil))
              ((symbol-function 'zerostack--restart-detached-session)
               (lambda (session) (push (plist-get session :id) restarted))))
      (zerostack-restart-idle-sessions)
      (should (equal (reverse restarted) '("idle" "legacy"))))))

(ert-deftest zerostack-test-detached-restart-does-not-open-chat ()
  (let (controller)
    (unwind-protect
        (cl-letf (((symbol-function 'zerostack-restart-daemon)
                   (lambda ()
                     (setq controller (current-buffer))
                     (should (bound-and-true-p zerostack--detached-restart))
                     (should (equal zerostack--session "detached"))
                     (should (= zerostack--pid 1234))
                     (should (equal default-directory "/tmp/")))))
          (zerostack--restart-detached-session
           '(:id "detached" :pid 1234 :socket "/tmp/sock" :cwd "/tmp"))
          (should-not (get-buffer-window controller)))
      (when (buffer-live-p controller) (kill-buffer controller)))))

(ert-deftest zerostack-test-detached-controller-closes-on-startup ()
  (let ((client (generate-new-buffer " *zerostack-detached-test*"))
        (stderr (generate-new-buffer " *zerostack-detached-stderr*"))
        connected)
    (unwind-protect
        (progn
          (with-current-buffer client
            (setq-local zerostack--detached-restart t))
          (with-current-buffer stderr (insert "socket /tmp/daemon.sock\n"))
          (cl-letf (((symbol-function 'zerostack--connect-buffer)
                     (lambda (_) (setq connected t))))
            (zerostack--poll-server-startup client stderr))
          (should-not connected)
          (should-not (buffer-live-p client)))
      (when (buffer-live-p client) (kill-buffer client))
      (kill-buffer stderr))))

(ert-deftest zerostack-test-board-activity-without-chat-buffer ()
  (cl-letf (((symbol-function 'zerostack--find-chat-buffer) (lambda (&rest _) nil)))
    (dolist (case '(("idle" . zerostack-board-alive-face)
                    ("running" . zerostack-board-thinking-face)
                    ("waiting-permission" . zerostack-board-input-face)))
      (should (eq (zerostack-board--session-face
                   (list :id "detached" :alive t :activity (car case)))
                  (cdr case))))))

(ert-deftest zerostack-test-busy-restart-confirmation ()
  (zerostack-test--with-buffer
   (setq zerostack--thinking t zerostack--status "busy" zerostack--loop-active t)
   (puthash 1 '(:tool "bash") zerostack--pending-permissions)
   (let (confirm restarted)
     (cl-letf (((symbol-function 'yes-or-no-p) (lambda (_) confirm))
               ((symbol-function 'zerostack--restart-after-exit)
                (lambda (&rest _) (setq restarted t))))
       (should-error (zerostack-restart-daemon) :type 'user-error)
       (should-not restarted)
       (should zerostack--thinking)
       (should (zerostack--needs-input-p))
       (setq confirm t)
       (zerostack-restart-daemon)
       (should restarted)
       (should-not (zerostack--execution-active-p))
       (should-not zerostack--status)
       (should-not zerostack--ready-notify-timer)))))

(ert-deftest zerostack-test-attach-syncs-daemon-activity ()
  (zerostack-test--with-buffer
   (zerostack--handle-status '(:session (:activity "running")))
   (should zerostack--thinking)
   (puthash 1 '(:tool "bash") zerostack--pending-permissions)
   (zerostack--handle-status '(:session (:activity "waiting-permission")))
   (should (zerostack--needs-input-p))
   (zerostack--handle-status '(:session (:activity "idle")))
   (should-not (zerostack--execution-active-p))
   (should-not zerostack--ready-notify-timer)))

(ert-deftest zerostack-test-restart-attached-daemon ()
  (with-temp-buffer
    (setq-local zerostack--session "attached")
    (setq-local zerostack--socket "/tmp/session/sock")
    (setq-local zerostack--pid 1234)
    (setq-local zerostack--process 'connection)
    (let (events)
      (cl-letf (((symbol-function 'process-live-p) (lambda (p) (eq p 'connection)))
                ((symbol-function 'insert-file-contents) (lambda (&rest _) (insert "1234")))
                ((symbol-function 'signal-process) (lambda (pid signal) (push (list pid signal) events) 0))
                ((symbol-function 'zerostack--delete-current-processes) (lambda () (push 'disconnect events)))
                ((symbol-function 'zerostack--append-local-line) #'ignore)
                ((symbol-function 'zerostack--restart-after-exit)
                 (lambda (args pid _) (push (list args pid) events))))
        (zerostack-restart-daemon)
        (should (equal (reverse events) '((1234 term) disconnect (("--session" "attached") 1234))))))))

(ert-deftest zerostack-test-restart-rejects-unverified-pid ()
  (with-temp-buffer
    (setq-local zerostack--socket "/tmp/session/sock")
    (setq-local zerostack--pid 1234)
    (setq-local zerostack--process 'connection)
    (cl-letf (((symbol-function 'process-live-p) (lambda (p) (eq p 'connection)))
              ((symbol-function 'insert-file-contents) (lambda (&rest _) (insert "9999")))
              ((symbol-function 'signal-process) (lambda (&rest _) (ert-fail "must not signal"))))
      (should-error (zerostack-restart-daemon) :type 'user-error))))

(ert-deftest zerostack-test-restart-waits-for-exit-and-times-out-safely ()
  (with-temp-buffer
    (let (callback started notice)
      (cl-letf (((symbol-function 'process-attributes) (lambda (_) '((pid . 1234))))
                ((symbol-function 'run-at-time) (lambda (_time _repeat fn) (setq callback fn) 'timer))
                ((symbol-function 'zerostack--start-server) (lambda (args) (setq started args)))
                ((symbol-function 'zerostack--append-local-line) (lambda (text _) (setq notice text))))
        (zerostack--restart-after-exit '("--session" "attached") 1234 (+ (float-time) 5))
        (should callback)
        (should-not started)
        (zerostack--restart-after-exit nil 1234 0)
        (should (string-match-p "no replacement started" notice))
        (should-not started)
        (cl-letf (((symbol-function 'process-attributes) (lambda (_) nil)))
          (funcall callback)
          (should (equal started '("--session" "attached"))))))))

(ert-deftest zerostack-test-both-frontends-survive-launching-service-exit ()
  (let* ((default-directory temporary-file-directory)
         (root (make-temp-file "zerostack-shared-launch-" t))
         (executable (executable-find "zerostack"))
         (library (locate-library "zerostack"))
         (process-environment (append (list (concat "ZS_DATA_DIR=" root)
                                            (concat "ZS_CONFIG_DIR=" root)
                                            (concat "ZS_RUNTIME_DIR=" root "/runtime"))
                                      process-environment))
         pids connection reply)
    (unwind-protect
        (progn
          (with-temp-file (expand-file-name "config.toml" root)
            (insert "mcp-servers = {}\n"))
          (dolist (frontend '(emacs cli))
            (let* ((flags '("--provider" "openai" "--model" "gpt-4o" "--api-key" "test-only"
                            "--no-tools" "--no-context-files"))
                   (command
                    (if (eq frontend 'cli)
                        (append (list executable "session" "start" "--path" root
                                      "--provider" "openai" "--model" "gpt-4o") nil)
                      (list (expand-file-name invocation-name invocation-directory)
                            "--batch" "-Q" "-l" library "--eval"
                            (prin1-to-string
                             `(progn
                                (zerostack-mode)
                                (setq zerostack-command ,executable)
                                (zerostack--start-server ',flags)
                                (let ((deadline (+ (float-time) 35)))
                                  (while (and (not zerostack--pid) (< (float-time) deadline))
                                    (sleep-for 0.05)))
                                (unless zerostack--pid (error "daemon did not become ready"))
                                (princ (json-encode
                                        (list :pid zerostack--pid :socket zerostack--socket
                                              :session zerostack--session)))
                                (kill-emacs 0))))))
                   metadata pid socket)
              (let ((process-environment (cons "OPENAI_API_KEY=test-only" process-environment)))
                (with-temp-buffer
                  (should (zerop
                           (apply #'call-process "systemd-run" nil (list t nil) nil
                                  (append '("--user" "--wait" "--collect" "--quiet" "--pipe"
                                            "--service-type=exec" "--setenv=ZS_DATA_DIR"
                                            "--setenv=ZS_CONFIG_DIR" "--setenv=ZS_RUNTIME_DIR"
                                            "--setenv=OPENAI_API_KEY")
                                          (list (concat "--working-directory=" root) "--") command))))
                  (goto-char (point-min))
                  (setq metadata (json-parse-buffer :object-type 'plist))))
              (setq pid (plist-get metadata :pid) socket (plist-get metadata :socket))
              (push pid pids)
              (should (process-attributes pid))
              (with-temp-buffer
                (insert-file-contents (format "/proc/%s/cgroup" pid))
                (should (string-match-p "/zerostack-.*\\.service" (buffer-string)))
                (should-not (string-match-p "/emacs.service" (buffer-string))))
              (dotimes (_ 2)
                (setq reply "")
                (setq connection
                      (make-network-process
                       :name "shared-launch-reattach" :family 'local :service socket
                       :coding 'utf-8-unix :noquery t
                       :filter (lambda (_process text) (setq reply (concat reply text)))))
                (process-send-string connection "(status :request 1)\n")
                (zerostack-test--wait-until (lambda () (string-match-p "(status " reply)))
                (should (string-match-p (regexp-quote (plist-get metadata :session)) reply))
                (delete-process connection)))))
      (when (and connection (process-live-p connection)) (delete-process connection))
      (dolist (pid pids)
        (when (and pid (process-attributes pid)) (signal-process pid 'term)))
      (sleep-for 0.1)
      (delete-directory root t))))

(ert-deftest zerostack-test-startup-timeout-keeps-daemon-running ()
  (let ((client (generate-new-buffer " *zerostack-timeout*"))
        (stderr (generate-new-buffer " *zerostack-timeout-log*"))
        cancelled notice)
    (unwind-protect
        (progn
          (with-current-buffer client
            (setq-local zerostack--server-process 'monitor)
            (setq-local zerostack--startup-timer 'timer))
          (cl-letf (((symbol-function 'process-get)
                     (lambda (_ key)
                       (pcase key
                         ('zerostack-startup-deadline 0)
                         ('zerostack-log-file "/tmp/daemon.log"))))
                    ((symbol-function 'file-readable-p) (lambda (_) nil))
                    ((symbol-function 'cancel-timer) (lambda (timer) (setq cancelled timer)))
                    ((symbol-function 'delete-process) (lambda (_) (ert-fail "must not stop daemon")))
                    ((symbol-function 'zerostack--append-local-line)
                     (lambda (text _) (setq notice text))))
            (zerostack--poll-server-startup client stderr))
          (should (eq cancelled 'timer))
          (should (string-match-p "startup timed out" notice))
          (with-current-buffer client
            (should-not zerostack--startup-timer)
            (should (eq zerostack--server-process 'monitor))))
      (kill-buffer client)
      (kill-buffer stderr))))

(defmacro zerostack-test--with-buffer (&rest body)
  "Run BODY in a temporary `zerostack-mode' buffer."
  (declare (indent 0) (debug t))
  `(let ((buffer (generate-new-buffer " *zerostack-test*"))
         (zerostack-test-notifications nil)
         (zerostack-notify-function #'zerostack-test--record-notification))
     (unwind-protect
         (with-current-buffer buffer
           (zerostack-mode)
           (setq zerostack-auctex-preview nil)
           ,@body)
       (when (buffer-live-p buffer)
         (kill-buffer buffer)))))

(ert-deftest zerostack-test-question-selection-and-draft ()
  (zerostack-test--with-buffer
    (zerostack--insert-input "draft")
    (let ((event '(:type question-request :request 4 :question "Color?" :options ("Red" "Blue")))
          sent)
      (setq zerostack--send-function (lambda (line) (setq sent (read line))))
      (zerostack--handle-event event)
      (zerostack--handle-event event)
      (should (zerostack--needs-input-p))
      (should-not (zerostack--pending-permissions-p))
      (should-not (string-match-p "allow always" (buffer-string)))
      (let ((last-command-event ?2)) (zerostack-question-digit))
      (zerostack-send-input)
      (should (equal sent '(question-answer :request 4 :decision answer :text "Blue")))
      (zerostack--handle-event '(:type question-answered :request 4))
      (should-not zerostack-question-mode)
      (should (equal "draft" (buffer-substring-no-properties zerostack--input-marker zerostack--controls-start-marker))))))

(ert-deftest zerostack-test-question-custom-and-cancel ()
  (zerostack-test--with-buffer
    (let (sent)
      (setq zerostack--send-function (lambda (line) (setq sent (read line))))
      (zerostack--handle-event '(:type question-request :request 5 :question "Name?"))
      (zerostack--handle-event '(:type question-request :request 6 :question "Age?"))
      (zerostack--insert-input "one\ntwo")
      (zerostack-send-input)
      (should (equal sent '(question-answer :request 5 :decision answer :text "one\ntwo")))
      (zerostack--handle-event '(:type question-answered :request 5))
      (zerostack-question-cancel)
      (should (equal sent '(question-answer :request 6 :decision cancel))))))

(defmacro zerostack-test--with-board-buffer (&rest body)
  "Run BODY in a temporary `zerostack-board-mode' buffer."
  (declare (indent 0) (debug t))
  `(let ((buffer (generate-new-buffer " *zerostack-board-test*")))
     (unwind-protect
         (with-current-buffer buffer
           (zerostack-board-mode)
           ,@body)
       (when (buffer-live-p buffer)
         (kill-buffer buffer)))))

(defun zerostack-test--decode-line (line)
  "Decode one sent protocol LINE."
  (car (read-from-string line)))

(defun zerostack-test--sent-forms (sent)
  "Return SENT protocol lines as decoded forms in send order."
  (mapcar #'zerostack-test--decode-line (nreverse sent)))

(defun zerostack-test--expand-project (path)
  "Mark project PATH expanded in the test board."
  (zerostack-board--set-session-limit (format "project:%s" path) 5))

(defun zerostack-test--wait-until (predicate &optional timeout)
  "Wait until PREDICATE returns non-nil, or fail after TIMEOUT seconds."
  (let ((deadline (+ (float-time) (or timeout 2.0)))
        result)
    (while (and (not (setq result (funcall predicate)))
                (< (float-time) deadline))
      (accept-process-output nil 0.02))
    (unless result
      (ert-fail "timed out waiting for asynchronous condition"))
    result))

(defconst zerostack-test--tool-artifact
  '(:kind tool-output
	  :path "/tmp/zerostack-tool.txt"
	  :mime "text/plain; charset=utf-8"
	  :bytes 17
	  :preview "tool preview"
	  :ephemeral t
	  :expires process-exit))

(defconst zerostack-test--latex-artifact
  '(:kind latex-source
	  :path "/tmp/zerostack-latex.tex"
	  :mime "text/x-tex; charset=utf-8"
	  :bytes 99
	  :preview "\\documentclass{article}"
	  :ephemeral t
	  :expires process-exit))

(defconst zerostack-test--latex-svg-artifact
  '(:kind latex-svg
	  :path "/tmp/zerostack-latex.svg"
	  :mime "image/svg+xml"
	  :bytes 88
	  :preview "<svg"
	  :ephemeral t
	  :expires process-exit))

(defconst zerostack-test--latex-item
  `(:id "turn-1-latex-1"
	:display nil
	:source "x^2"
	:line-start 2
	:col-start 2
	:line-end 2
	:col-end 8
	:artifact ,zerostack-test--latex-artifact
	:svg-artifact ,zerostack-test--latex-svg-artifact))

(defconst zerostack-test--board-snapshot
  '(zerostack-board
    :version 1
    :provider "openai-codex"
    :model "gpt-5.5"
    :subagent-provider "openrouter"
    :subagent-model "deepseek/deepseek-chat-v3.1"
    :subagent-models ("deepseek-v4-pro" "gpt-5.5")
    :subagents-enabled t
    :projects
    ((:name "live-repo"
	    :path "/repo/live"
	    :repo "/repo/live/.git"
	    :alive t
	    :updated-at "2026-06-20T00:00:00Z"
	    :worktrees
	    ((:path "/repo/live-wt"
		    :branch "feature"
		    :description "feature work"
		    :alive t
		    :sessions
		    ((:id "live-session"
			  :short-id "live-ses"
			  :title "Live session"
			  :cwd "/repo/live-wt"
			  :model "model"
			  :provider "provider"
			  :subagents-enabled nil
			  :created-at "2026-06-20T00:00:00Z"
			  :updated-at "2026-06-20T00:00:00Z"
			  :message-count 2
			  :tokens 10
			  :context-window 100
			  :cost 0.1
			  :alive t
			  :pid 123
			  :socket "/tmp/live.sock")
		     (:id "dead-session"
			  :short-id "dead-ses"
			  :title "Dead session"
			  :cwd "/repo/live-wt"
			  :model "model"
			  :provider "provider"
			  :created-at "2026-06-19T00:00:00Z"
			  :updated-at "2026-06-19T00:00:00Z"
			  :message-count 1
			  :tokens 5
			  :context-window 100
			  :cost 0.0
			  :alive nil
			  :pid nil
			  :socket nil)))
	     (:path "/repo/live-other"
		    :branch "main"
		    :description ""
		    :alive nil
		    :sessions nil)))
     (:name "dead-repo"
	    :path "/repo/dead"
	    :repo "/repo/dead/.git"
	    :alive nil
	    :updated-at "2026-06-18T00:00:00Z"
	    :worktrees
	    ((:path "/repo/dead"
		    :branch "main"
		    :description ""
		    :alive nil
		    :sessions
		    ((:id "old-session"
			  :short-id "old-sess"
			  :title "Old session"
			  :cwd "/repo/dead"
			  :model "model"
			  :provider "provider"
			  :created-at "2026-06-18T00:00:00Z"
			  :updated-at "2026-06-18T00:00:00Z"
			  :message-count 1
			  :tokens 1
			  :context-window 100
			  :cost 0.0
			  :alive nil
			  :pid nil
			  :socket nil))))))
    :loose-workspaces
    ((:path "/nongit/work"
	    :alive nil
	    :updated-at "2026-06-17T00:00:00Z"
	    :sessions
	    ((:id "loose-session"
		  :short-id "loose-se"
		  :title "Loose session"
		  :cwd "/nongit/work"
		  :model "model"
		  :provider "provider"
		  :created-at "2026-06-17T00:00:00Z"
		  :updated-at "2026-06-17T00:00:00Z"
		  :message-count 1
		  :tokens 1
		  :context-window 100
		  :cost 0.0
		  :alive nil
		  :pid nil
		  :socket nil))))))

(ert-deftest zerostack-test-board-refresh-does-not-block ()
  (zerostack-test--with-board-buffer
   (let* ((script (make-temp-file "zerostack-slow-board-"))
          (zerostack-command script)
          (started (float-time)))
     (unwind-protect
         (progn
           (with-temp-file script
             (insert "#!/bin/sh\nsleep 0.3\nprintf '(zerostack-board :projects nil :loose-workspaces nil)'\n"))
           (set-file-modes script #o700)
           (zerostack-board-refresh)
           (should (< (- (float-time) started) 0.2))
           (zerostack-test--wait-until
            (lambda () zerostack-board--snapshot))
           (should (eq (car zerostack-board--snapshot) 'zerostack-board)))
        (delete-file script)))))

(ert-deftest zerostack-test-board-refresh-ignores-stderr-warnings ()
  (zerostack-test--with-board-buffer
   (let* ((script (make-temp-file "zerostack-noisy-board-"))
          (zerostack-command script))
     (unwind-protect
         (progn
           (with-temp-file script
             (insert "#!/bin/sh\nprintf \"warning: stale config key\" >&2\nprintf '(zerostack-board :projects nil :loose-workspaces nil)'\n"))
           (set-file-modes script #o700)
           (zerostack-board-refresh)
           (zerostack-test--wait-until
            (lambda () zerostack-board--snapshot))
           (should (eq (car zerostack-board--snapshot) 'zerostack-board))
           ;; The synchronous fetch reads only stdout as well.
           (should (eq (car (zerostack-board--fetch)) 'zerostack-board)))
       (delete-file script)))))

(ert-deftest zerostack-test-board-refresh-ignores-repeats-and-cleans-up ()
  (zerostack-test--with-board-buffer
   (let ((zerostack-command shell-file-name)
         (original (symbol-function 'make-process))
         processes)
     (cl-letf (((symbol-function 'make-process)
                (lambda (&rest args)
                  (setq args (plist-put args :command
                                        (list shell-file-name "-c"
                                              "sleep 0.1; printf '(zerostack-board)'")))
                  (let ((process (apply original args)))
                    (push process processes)
                    process))))
       (zerostack-board-refresh)
       (dotimes (_ 5) (zerostack-board-refresh))
       (should (= (length processes) 1))
       (zerostack-test--wait-until
        (lambda () (not zerostack-board--refresh-process)))
       (should (= (length processes) 1))
       (dolist (process processes)
         (should-not (buffer-live-p (process-buffer process))))))))

(ert-deftest zerostack-test-board-refresh-errors-preserve-snapshot ()
  (dolist (command '("printf failure; exit 1" "printf '('" "printf '(wrong)'"))
    (zerostack-test--with-board-buffer
     (let ((original (symbol-function 'make-process))
           output)
       (setq zerostack-board--snapshot zerostack-test--board-snapshot)
       (cl-letf (((symbol-function 'make-process)
                  (lambda (&rest args)
                    (setq output (plist-get args :buffer))
                    (apply original
                           (plist-put args :command
                                      (list shell-file-name "-c" command))))))
         (zerostack-board-refresh)
         (zerostack-test--wait-until
          (lambda () (not zerostack-board--refresh-process)))
         (should (equal zerostack-board--snapshot zerostack-test--board-snapshot))
         (should-not (buffer-live-p output)))))))

(ert-deftest zerostack-test-board-refresh-renders-tree ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (setq-local zerostack-board--fetch-function
               (lambda () zerostack-test--board-snapshot))
   (zerostack-board-refresh)
   (should (equal zerostack-board--snapshot zerostack-test--board-snapshot))
   (let ((text (buffer-string)))
     (should (string-match-p "\\* project live-repo" text))
     (should (string-match-p "  ▸ \\* feature work  feature  live-wt/" text))
     (should-not (string-match-p "Live session" text))
     (should (string-match-p "  ▾   (no description)  main  live-other/" text))
     (should (string-match-p "other workspaces" text))
     (should (string-match-p "workspace  work/" text))
     (should-not (string-match-p "workspace  work/  /nongit/work" text))
     (should (string-match-p "Loose session" text))
     (should (< (string-match "project live-repo" text)
                (string-match "project dead-repo" text))))
   (goto-char (point-min))
   (search-forward "live-wt/")
   (let* ((item (get-text-property (1- (point)) 'zerostack-board-item))
          (session (plist-get item :session-item)))
     (should (eq (plist-get item :type) 'worktree))
     (should (equal (plist-get session :socket) "/tmp/live.sock")))
   (should (eq (get-text-property (1- (point)) 'face) 'zerostack-board-alive-face))
   (goto-char (point-min))
   (search-forward "project live-repo")
   (should (eq (get-text-property (point) 'face) 'zerostack-board-alive-face))))

(ert-deftest zerostack-test-board-renders-needs-attention-and-dismisses ()
  (zerostack-test--with-board-buffer
   (let* ((attention (zerostack-test--session-plist "attention-session" "Ready session" "2026-06-21T00:00:00Z" t))
          (snapshot `(zerostack-board
                      :version 1
                      :needs-attention (,attention)
                      :projects nil
                      :loose-workspaces nil))
          dismissed refreshed)
     (cl-letf (((symbol-function 'call-process)
                (lambda (program _infile _buffer _display &rest args)
                  (push (cons program args) dismissed)
                  0))
               ((symbol-function 'yes-or-no-p)
                (lambda (&rest _) (error "should not confirm attention dismiss")))
               ((symbol-function 'zerostack-board-refresh)
                (lambda () (setq refreshed t))))
       (zerostack-board--render snapshot)
       (let ((text (buffer-string)))
         (should (string-match-p "needs attention" text))
         (should (string-match-p "Ready session" text))
         (should (string-match-p "/repo/many" text))
         (should (string-match-p "dismiss" text)))
       (goto-char (point-min))
       (search-forward "dismiss")
       (push-button (button-at (1- (point))))
       (goto-char (point-min))
       (search-forward "Ready session")
       (zerostack-board-stop-at-point)
       (goto-char (point-min))
       (search-forward "Ready session")
       (zerostack-board-trash-at-point)
        (should (equal dismissed
                       (make-list 3 (cons zerostack-command '("--emacs-dismiss-attention" "attention-session")))))
        (should refreshed)))))

(ert-deftest zerostack-test-board-jump-uses-completion ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (zerostack-board--render zerostack-test--board-snapshot)
   (let (choices)
     (cl-letf (((symbol-function 'completing-read)
                (lambda (_prompt collection &rest _)
                  (setq choices (mapcar #'car collection))
                  (cl-find-if (lambda (choice) (string-match-p "Loose session" choice)) choices))))
       (zerostack-board-jump))
     (should (cl-some (lambda (choice) (string-match-p "project: .*live-repo" choice)) choices))
     (should (cl-some (lambda (choice) (string-match-p "session: .*Loose session" choice)) choices))
     (should (looking-at "    .*Loose session")))))

(ert-deftest zerostack-test-board-open-attention-dismisses-and-opens ()
  (zerostack-test--with-board-buffer
   (let* ((attention (zerostack-test--session-plist "attention-session" "Ready session" "2026-06-21T00:00:00Z" t))
          (snapshot `(zerostack-board
                      :version 1
                      :needs-attention (,attention)
                      :projects nil
                      :loose-workspaces nil))
          dismissed
          opened)
     (cl-letf (((symbol-function 'completing-read)
                (lambda (_prompt collection &rest _)
                  (caar collection)))
               ((symbol-function 'call-process)
                (lambda (program _infile _buffer _display &rest args)
                  (push (cons program args) dismissed)
                  0))
               ((symbol-function 'zerostack-board-refresh)
                (lambda () nil))
               ((symbol-function 'zerostack-board--open-session)
                (lambda (item) (setq opened item))))
       (zerostack-board--render snapshot)
       (zerostack-board-open-attention)
       (should (equal dismissed
                      (list (cons zerostack-command '("--emacs-dismiss-attention" "attention-session")))))
       (should (equal (plist-get opened :id) "attention-session"))
       (should (plist-get opened :attention))))))

(ert-deftest zerostack-remote-board-global-needs-attention-queue ()
  (zerostack-test--with-board-buffer
   (let* ((local (zerostack-test--session-plist
                  "local-attn" "Local ready" "2026-06-21T00:00:00Z" t))
          (remote (zerostack-test--session-plist
                   "remote-attn" "Remote ready" "2026-06-21T00:01:00Z" t))
          (local-snapshot
           `(zerostack-board
             :version 1
             :needs-attention (,local)
             :projects nil
             :loose-workspaces
             ((:path "/local" :alive t :updated-at "2026-06-21T00:00:00Z"
               :sessions (,local)))))
          (machine
           (make-zerostack-machine
            :host "lab"
            :snapshot
            `(zerostack-board
              :version 1
              :needs-attention (,remote)
              :projects nil
              :loose-workspaces
              ((:path "/remote" :alive t :updated-at "2026-06-21T00:01:00Z"
                :sessions (,remote))))))
          (zerostack-board--machines (list machine))
          dismissed opened)
     (cl-letf (((symbol-function 'zerostack-board-refresh)
                (lambda () nil))
               ((symbol-function 'call-process)
                (lambda (&rest _) (ert-fail "remote row dismissed locally")))
               ((symbol-function 'zerostack-board--remote-action)
                (lambda (host args) (push (list host args) dismissed)))
               ((symbol-function 'zerostack-board--open-session)
                (lambda (item) (setq opened item))))
       (zerostack-board--render local-snapshot)
       (let ((text (buffer-string))
             (headings 0)
             (pos 0))
         (while (string-match "needs attention" text pos)
           (setq headings (1+ headings) pos (match-end 0)))
         (should (= headings 1))
         (should (string-match-p "\\[lab\\] Remote ready" text))
         (should (string-match-p "Local ready" text))
         (should (< (string-match "Remote ready" text)
                    (string-match "Local ready" text))))
       (goto-char (point-min))
       (search-forward "Remote ready")
       (backward-char)
       (let ((item (zerostack-board--item-at-point)))
         (should (equal (plist-get item :host) "lab"))
         (should (plist-get item :attention)))
       ;; A opens any host's attention row selected from the global queue.
       (cl-letf (((symbol-function 'completing-read)
                  (lambda (_prompt collection &rest _)
                    (caar (cl-remove-if-not
                           (lambda (candidate)
                             (string-match-p "Remote ready" (car candidate)))
                           collection)))))
         (zerostack-board-open-attention))
       (should (equal dismissed
                      '(("lab" ("--emacs-dismiss-attention" "remote-attn")))))
       (should (equal (plist-get opened :host) "lab"))
       (should (equal (plist-get opened :id) "remote-attn"))
       ;; Folding the machine hides its tree, not the global queue.
        (zerostack-board--set-fold (zerostack-board--machine-fold-key "lab") 'folded)
       (zerostack-board--render local-snapshot)
       (let ((text (buffer-string))
             (remote-rows 0)
             (pos 0))
         (while (string-match "Remote ready" text pos)
           (setq remote-rows (1+ remote-rows) pos (match-end 0)))
         (should (= remote-rows 1))
         (should (string-match-p "\\[lab\\] Remote ready" text)))
       ;; The queue still appears when only a remote snapshot has attention.
        (zerostack-board--set-fold (zerostack-board--machine-fold-key "lab") nil)
       (zerostack-board--render
        '(zerostack-board :version 1 :projects nil :loose-workspaces nil))
       (should (string-match-p "needs attention" (buffer-string)))
       (should (string-match-p "\\[lab\\] Remote ready" (buffer-string)))))))

(ert-deftest zerostack-test-board-tab-cycles-fold-states-and-prefix-depth ()
  (zerostack-test--with-board-buffer
   (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
   (zerostack-board--render zerostack-test--board-snapshot)
   (goto-char (point-min))
   (search-forward "project live-repo")
   (backward-char)
   (let ((fold (get-text-property (point) 'zerostack-board-fold)))
     (should (eq (plist-get fold :kind) 'project))
     (should (eq (plist-get fold :mode) 'auto)))
   (should (string-match-p "▸ \\* project live-repo" (buffer-string)))
   (zerostack-board-toggle) ; auto -> children
   (should (string-match-p "▾ \\* project live-repo" (buffer-string)))
   (should (string-match-p "▸ \\* feature work" (buffer-string)))
   (should-not (string-match-p "Live session" (buffer-string)))
   (goto-char (point-min))
   (search-forward "project live-repo")
   (backward-char)
   (should (eq (plist-get (get-text-property (point) 'zerostack-board-fold) :mode)
               'children))
   (zerostack-board-toggle) ; children -> subtree
   (should (string-match-p "Live session" (buffer-string)))
   (goto-char (point-min))
   (search-forward "project live-repo")
   (backward-char)
   (zerostack-board-toggle) ; subtree -> folded
   (should (string-match-p "▸ \\* project live-repo" (buffer-string)))
   (should-not (string-match-p "feature work" (buffer-string)))
   (should-not (string-match-p "Live session" (buffer-string)))
   (goto-char (point-min))
   (search-forward "project live-repo")
   (backward-char)
   (zerostack-board-toggle) ; folded -> children
   (should (string-match-p "feature work" (buffer-string)))
   (should-not (string-match-p "Live session" (buffer-string)))
   ;; C-u TAB expands the subtree; a negative prefix folds it.
   (zerostack-board-toggle 4)
   (should (string-match-p "Live session" (buffer-string)))
   (goto-char (point-min))
   (search-forward "project live-repo")
   (backward-char)
   (zerostack-board-toggle -1)
   (should (string-match-p "▸ \\* project live-repo" (buffer-string)))
   (should-not (string-match-p "feature work" (buffer-string)))
   (should (eq (zerostack-board--fold-state
                (zerostack-board--fold-key "project" nil "/repo/live"))
               'folded))))

(ert-deftest zerostack-test-board-depth-and-toggle-all ()
  (zerostack-test--with-board-buffer
   (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
   (zerostack-board--render zerostack-test--board-snapshot)
   (zerostack-board-toggle 1)
   (should (= zerostack-board--depth 1))
   (should (string-match-p "▸ \\* project live-repo" (buffer-string)))
   (should-not (string-match-p "feature work" (buffer-string)))
   (should-not (string-match-p "Old session" (buffer-string)))
   (should-not (string-match-p "Loose session" (buffer-string)))
   (zerostack-board-toggle 2)
   (should (string-match-p "▾ \\* project live-repo" (buffer-string)))
   (should (string-match-p "▸ \\* feature work" (buffer-string)))
   (should-not (string-match-p "Live session" (buffer-string)))
   (should-not (string-match-p "Loose session" (buffer-string)))
   (zerostack-board-toggle 3)
   (should (string-match-p "Live session" (buffer-string)))
   (should (string-match-p "Old session" (buffer-string)))
   (should (string-match-p "Loose session" (buffer-string)))
   (zerostack-board-toggle-all)
   (should (string-match-p "▸ Projects (2)" (buffer-string)))
   (should (string-match-p "▸ Other workspaces (1)" (buffer-string)))
   (should-not (string-match-p "project live-repo" (buffer-string)))
   (should-not (string-match-p "feature work" (buffer-string)))
   (should-not (string-match-p "Loose session" (buffer-string)))
   (zerostack-board-toggle-all)
   (should (string-match-p "Live session" (buffer-string)))
   (should (string-match-p "Old session" (buffer-string)))
   (should (string-match-p "Loose session" (buffer-string)))))

(ert-deftest zerostack-test-board-categories-collapse-and-expand ()
  (zerostack-test--with-board-buffer
   (let* ((project-session (zerostack-test--session-plist
                            "s1" "Session one" "2026-06-20T00:00:00Z"))
          (loose-session (zerostack-test--session-plist
                          "s2" "Loose session" "2026-06-20T00:00:00Z"))
          (missing-session (zerostack-test--session-plist
                            "s3" "Missing session" "2026-06-20T00:00:00Z"))
          (snapshot
           `(zerostack-board
             :version 1
             :projects
             ((:name "repo" :path "/repo" :repo "/repo/.git"
               :alive nil :updated-at "2026-06-20T00:00:00Z"
               :worktrees
               ((:path "/repo" :branch "main" :description ""
                 :alive nil :sessions (,project-session)))))
             :loose-workspaces
             ((:path "/loose" :alive nil :updated-at "2026-06-20T00:00:00Z"
               :sessions (,loose-session)))
             :missing-directories
             ((:path "/gone" :alive nil :updated-at "2026-06-20T00:00:00Z"
               :sessions (,missing-session))))))
     (setq-local zerostack-board--snapshot snapshot)
     (zerostack-board--render snapshot)
     (let ((text (buffer-string)))
        (should (string-match-p "▾ Projects (1)   1 session" text))
        (should (string-match-p "▾ Other workspaces (1)   1 session" text))
        (should (string-match-p "▾ Missing directories (1)   1 session" text))
       (should (string-match-p "Session one" text))
       (should (string-match-p "Loose session" text))
       (should (string-match-p "Missing session" text)))
     (goto-char (point-min))
     (search-forward "Projects (1)")
     (backward-char)
     (let ((fold (get-text-property (point) 'zerostack-board-fold)))
       (should (eq (plist-get fold :kind) 'category)))
     (zerostack-board-toggle) ; open -> folded
     (let ((text (buffer-string)))
       (should (string-match-p "▸ Projects (1)" text))
       (should-not (string-match-p "Session one" text))
       (should (string-match-p "Loose session" text))
       (should (string-match-p "Missing session" text)))
     (goto-char (point-min))
     (search-forward "Projects (1)")
     (backward-char)
     (zerostack-board-toggle) ; folded -> children
     (let ((text (buffer-string)))
       (should (string-match-p "▾ Projects (1)" text))
       (should (string-match-p "project repo" text))
       (should-not (string-match-p "Session one" text)))
     (goto-char (point-min))
     (search-forward "Projects (1)")
     (backward-char)
     (zerostack-board-toggle) ; children -> subtree
     (should (string-match-p "Session one" (buffer-string)))
     ;; Missing directories is its own collapsible category too.
     (goto-char (point-min))
     (search-forward "Missing directories (1)")
     (backward-char)
     (zerostack-board-toggle) ; open -> folded
     (let ((text (buffer-string)))
       (should (string-match-p "▸ Missing directories (1)" text))
       (should-not (string-match-p "Missing session" text))))))

(ert-deftest zerostack-test-board-project-expands-under-children-category ()
  (zerostack-test--with-board-buffer
   (let* ((session (zerostack-test--session-plist
                    "s1" "Session one" "2026-06-20T00:00:00Z"))
          (snapshot `(zerostack-board
                      :version 1
                      :projects
                      ((:name "repo" :path "/repo" :repo "/repo/.git"
                        :alive nil :updated-at "2026-06-20T00:00:00Z"
                        :worktrees
                        ((:path "/repo" :branch "main" :description ""
                          :alive nil :sessions (,session)))))
                      :loose-workspaces nil)))
     (setq-local zerostack-board--snapshot snapshot)
     (zerostack-board--render snapshot)
     (dotimes (_ 2)
       (goto-char (point-min))
       (search-forward "Projects (1)")
       (backward-char)
       (zerostack-board-toggle))
     (let ((text (buffer-string)))
       (should (string-match-p "▾ Projects (1)" text))
       (should (string-match-p "▸   project repo" text))
       (should-not (string-match-p "Session one" text)))
     (goto-char (point-min))
     (search-forward "project repo")
     (backward-char)
     (zerostack-board-toggle)
     (let ((text (buffer-string)))
       (should (string-match-p "▾   project repo" text))
       (should (string-match-p "main" text))
       (should-not (string-match-p "Session one" text)))
     (goto-char (point-min))
     (search-forward "project repo")
     (backward-char)
     (zerostack-board-toggle)
     (should (string-match-p "Session one" (buffer-string))))))

(ert-deftest zerostack-test-board-fold-summaries ()
  (zerostack-test--with-board-buffer
   (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
   (zerostack-board--render zerostack-test--board-snapshot)
   (let ((text (buffer-string)))
     (should (string-match-p "▾ Projects (2)   3 sessions · 1 live" text))
     (should (string-match-p "▾ Other workspaces (1)   1 session" text))
     (should (string-match-p "project live-repo  /repo/live.*2 sessions · 1 live" text)))
   ;; Fold a workspace and check its summary.
   (goto-char (point-min))
   (search-forward "workspace  work/")
   (backward-char)
   (zerostack-board-toggle)
   (should (string-match-p "workspace  work/[^\n]*1 session" (buffer-string)))
   ;; Expand project to children; its folded worktree carries a summary.
   (goto-char (point-min))
   (search-forward "project live-repo")
   (backward-char)
   (zerostack-board-toggle) ; auto -> children
   (should (string-match-p "feature work  feature  live-wt/[^\n]*2 sessions · 1 live"
                           (buffer-string)))))

(ert-deftest zerostack-test-board-toggle-all-machines ()
  (zerostack-test--with-board-buffer
   (let* ((session (zerostack-test--session-plist
                    "remote-session" "Remote session" "2026-06-20T00:00:00Z"))
          (local (list 'zerostack-board :version 1 :ssh-hosts '("lab")
                       :projects nil :loose-workspaces nil))
          (remote `(zerostack-board
                    :version 1
                    :projects
                    ((:name "repo" :path "/repo" :repo "/repo/.git"
                      :alive nil :updated-at "2026-06-20T00:00:00Z"
                      :worktrees
                      ((:path "/repo" :branch "main" :description ""
                        :alive nil :sessions (,session)))))
                    :loose-workspaces nil))
          (machine (make-zerostack-machine :host "lab" :snapshot remote)))
     (setq-local zerostack-board--snapshot local)
     (setq-local zerostack-board--machines (list machine))
     (zerostack-board--render local)
     (should (string-match-p "Remote session" (buffer-string)))
     (should (string-match-p "● connected   1 session" (buffer-string)))
     (zerostack-board-toggle-all)
     (should-not (string-match-p "Remote session" (buffer-string)))
     (should (string-match-p "▸ lab" (buffer-string)))
     (zerostack-board-toggle-all)
     (should (string-match-p "Remote session" (buffer-string)))
     (should (string-match-p "▾ lab" (buffer-string))))))

(ert-deftest zerostack-test-board-warns-when-linger-is-off ()
  (zerostack-test--with-board-buffer
   (let* ((local (list 'zerostack-board :version 1 :ssh-hosts '("lab")
                       :projects nil :loose-workspaces nil))
          (off '(zerostack-board :version 1 :linger off :linger-user "bianca2"
                                 :projects nil :loose-workspaces nil))
          (on '(zerostack-board :version 1 :linger on :linger-user "bianca2"
                                :projects nil :loose-workspaces nil))
          (machine (make-zerostack-machine :host "lab" :snapshot off)))
     (setq-local zerostack-board--snapshot local)
     (setq-local zerostack-board--machines (list machine))
     (zerostack-board--render local)
     (should (string-match-p "no linger" (buffer-string)))
     (should (string-match-p
              "loginctl enable-linger bianca2 on lab" (buffer-string)))
     (setf (zerostack-machine-snapshot machine) on)
     (zerostack-board--render local)
     (should-not (string-match-p "no linger" (buffer-string))))))

(ert-deftest zerostack-test-board-warns-when-local-linger-is-off ()
  (zerostack-test--with-board-buffer
   (let ((local '(zerostack-board :version 1 :linger off :linger-user "fal"
                                  :projects nil :loose-workspaces nil)))
     (setq-local zerostack-board--snapshot local)
     (zerostack-board--render local)
     (should (string-match-p
              (regexp-quote "loginctl enable-linger fal") (buffer-string)))
     (should-not (string-match-p "enable-linger fal on" (buffer-string))))))

(ert-deftest zerostack-test-board-fold-state-persists-and-resets ()
  (let* ((file (make-temp-file "zerostack-folds-" nil ".json"))
         (zerostack-board-folds-file file))
    (unwind-protect
        (progn
          (zerostack-test--with-board-buffer
           (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
           (zerostack-board--render zerostack-test--board-snapshot)
           (dotimes (_ 3)
             (goto-char (point-min))
             (search-forward "project live-repo")
             (backward-char)
             (zerostack-board-toggle))
           (should (eq (zerostack-board--fold-state
                        (zerostack-board--fold-key "project" nil "/repo/live"))
                       'folded))
           (should (file-exists-p file)))
          (zerostack-test--with-board-buffer
           (should (eq (zerostack-board--fold-state
                        (zerostack-board--fold-key "project" nil "/repo/live"))
                       'folded))
           (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
           (zerostack-board--render zerostack-test--board-snapshot)
           (should (string-match-p "▸ \\* project live-repo" (buffer-string)))
           (should-not (string-match-p "feature work" (buffer-string)))
           (zerostack-board-reset-folds)
           (should-not (zerostack-board--fold-state
                        (zerostack-board--fold-key "project" nil "/repo/live"))))
          (zerostack-test--with-board-buffer
           (should-not (zerostack-board--fold-state
                        (zerostack-board--fold-key "project" nil "/repo/live")))
           (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
           (zerostack-board--render zerostack-test--board-snapshot)
           (should (string-match-p "▸ \\* project live-repo" (buffer-string)))))
      (when (file-exists-p file)
        (delete-file file)))))

(ert-deftest zerostack-test-board-depth-persists-and-resets ()
  (let* ((file (make-temp-file "zerostack-depth-" nil ".json"))
         (zerostack-board-folds-file file))
    (unwind-protect
        (progn
          (zerostack-test--with-board-buffer
           (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
           (zerostack-board--render zerostack-test--board-snapshot)
           (zerostack-board-toggle 2)
           (should (= zerostack-board--depth 2)))
          (zerostack-test--with-board-buffer
           (should (= zerostack-board--depth 2))
           (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
           (zerostack-board--render zerostack-test--board-snapshot)
           (should (string-match-p "▾ \\* project live-repo" (buffer-string)))
           (should (string-match-p "▸ \\* feature work" (buffer-string)))
           (should-not (string-match-p "Live session" (buffer-string)))
           (zerostack-board-reset-folds)
           (should-not zerostack-board--depth))
          (zerostack-test--with-board-buffer
           (should-not zerostack-board--depth)))
      (when (file-exists-p file)
        (delete-file file)))))

(ert-deftest zerostack-test-board-subagent-folds-cycle-with-tab ()
  (zerostack-test--with-board-buffer
   (let* ((parent (zerostack-test--session-plist
                   "parent-session" "Parent session" "2026-06-14T00:00:00Z"))
          (child (plist-put (zerostack-test--session-plist
                             "child-session" "Child session" "2026-06-14T00:01:00Z")
                            :parent-session-id "parent-session"))
          (snapshot `(zerostack-board
                      :version 1
                      :projects
                      ((:name "repo" :path "/repo/many" :repo "/repo/many/.git"
                        :alive nil :updated-at "2026-06-14T00:01:00Z"
                        :worktrees
                        ((:path "/repo/many" :branch "main" :description ""
                          :alive nil :sessions (,child ,parent)))))
                      :loose-workspaces nil)))
     (setq-local zerostack-board--snapshot snapshot)
     (zerostack-test--expand-project "/repo/many")
     (zerostack-board--render snapshot)
     (should (string-match-p "\\+ show 1 subagent" (buffer-string)))
     (should-not (string-match-p "Child session" (buffer-string)))
     (goto-char (point-min))
     (search-forward "Parent session")
     (backward-char)
     (let ((fold (get-text-property (point) 'zerostack-board-fold)))
       (should (eq (plist-get fold :kind) 'subagents))
       (should (eq (plist-get fold :mode) 'auto)))
     (zerostack-board-toggle) ; auto -> children
     (should (string-match-p "Child session" (buffer-string)))
     (should-not (string-match-p "\\+ show 1 subagent" (buffer-string)))
     (goto-char (point-min))
     (search-forward "Parent session")
     (backward-char)
     (zerostack-board-toggle) ; children -> subtree
     (should (string-match-p "Child session" (buffer-string)))
     (goto-char (point-min))
     (search-forward "Parent session")
     (backward-char)
     (zerostack-board-toggle) ; subtree -> folded
     (should-not (string-match-p "Child session" (buffer-string)))
     (should-not (string-match-p "\\+ show .* subagent" (buffer-string)))
     (should (string-match-p "1 subagent" (buffer-string)))
     (should (eq (plist-get (get-text-property (point) 'zerostack-board-fold) :mode)
                 'folded))
     (goto-char (point-min))
     (search-forward "Parent session")
     (backward-char)
     (zerostack-board-toggle) ; folded -> children
     (should (string-match-p "Child session" (buffer-string))))))

(ert-deftest zerostack-test-board-colors-open-thinking-session-yellow ()
  (let ((chat (generate-new-buffer " *zerostack-open-session*")))
    (unwind-protect
        (progn
          (with-current-buffer chat
            (zerostack-mode)
            (setq zerostack--session "live-session"
                  zerostack--thinking t
                  zerostack--tokens 42
                  zerostack--context-window 100))
          (zerostack-test--with-board-buffer
           (zerostack-test--expand-project "/repo/live")
           (zerostack-board--render zerostack-test--board-snapshot)
           (goto-char (point-min))
           (search-forward "live-wt/")
           (should (eq (get-text-property (1- (point)) 'face)
                       'zerostack-board-thinking-face))
           (should (string-match-p "feature work  feature  live-wt/" (buffer-string)))))
      (when (buffer-live-p chat)
        (kill-buffer chat)))))

(defun zerostack-test--session-plist (id title updated &optional alive)
  "Return a board session plist for tests."
  `(:id ,id
	:short-id ,(substring id 0 (min 8 (length id)))
	:title ,title
	:cwd "/repo/many"
	:model "model"
	:provider "provider"
	:created-at ,updated
	:updated-at ,updated
	:message-count 1
	:tokens 1
	:context-window 100
	:cost 0.0
	:alive ,alive
	:pid ,(and alive 123)
	:socket ,(and alive (format "/tmp/%s.sock" id))))

(ert-deftest zerostack-test-board-subagents-start-collapsed-without-workspace-row ()
  (zerostack-test--with-board-buffer
   (let* ((parent (zerostack-test--session-plist
                   "parent-session" "Parent session" "2026-06-14T00:00:00Z"))
          (child (zerostack-test--session-plist
                  "child-session" "Child session" "2026-06-14T00:01:00Z"))
          (child (plist-put child :parent-session-id "parent-session"))
          (child (plist-put child :subagent-access "write"))
          (child (plist-put child :cwd "/tmp/subagent-workspace"))
          (snapshot `(zerostack-board
                      :version 1
                      :projects
                      ((:name "repo" :path "/repo/many" :repo "/repo/many/.git"
                              :alive nil :updated-at "2026-06-14T00:01:00Z"
                              :worktrees
                              ((:path "/repo/many" :branch "main" :description ""
                                      :alive nil :sessions (,child ,parent)))))
                      :loose-workspaces nil)))
     (zerostack-test--expand-project "/repo/many")
     (setq-local zerostack-board--snapshot snapshot)
     (zerostack-board--render snapshot)
     (let ((text (buffer-string)))
       (should (string-match-p "Parent session" text))
       (should (string-match-p "+ show 1 subagent" text))
       (should-not (string-match-p "write workspace" text))
       (should-not (string-match-p "Child session" text)))
     (goto-char (point-min))
     (search-forward "+ show 1 subagent")
     (backward-char)
     (zerostack-board-open-at-point)
     (let ((text (buffer-string)))
       (should (string-match-p "Child session" text))
       (should-not (string-match-p "write workspace" text))
       (should (< (string-match "Parent session" text)
                  (string-match "Child session" text)))))))

(ert-deftest zerostack-test-opening-subagent-session-uses-its-workspace-directory ()
  (let (opened-directory opened-worktree)
    (cl-letf (((symbol-function 'zerostack)
               (lambda (_args &optional _title _cwd worktree _session-id)
                 (setq opened-directory default-directory
                       opened-worktree worktree))))
      (zerostack-board--open-session
       '(:id "child-session"
         :title "Child session"
         :cwd "/tmp/subagent-workspace"
         :worktree-path "/tmp/subagent-workspace")))
    (should (equal opened-directory "/tmp/subagent-workspace/"))
    (should (equal opened-worktree "/tmp/subagent-workspace"))))

(ert-deftest zerostack-test-board-busy-rows-bypass-both-page-limits ()
  (zerostack-test--with-board-buffer
   (let* ((idle (cl-loop for i from 1 to 6 collect
                         (list :id (number-to-string i) :title (format "Idle%d" i)
                               :alive t :activity "idle")))
          (trees (cl-loop for i from 1 to 6 collect
                          (list :path (format "/tree%d" i) :branch (format "branch%d" i))))
          (snapshot `(zerostack-board :projects
                      ((:name "repo" :path "/repo" :worktrees
                        (,@trees (:path "/busy" :branch "busy-tree" :sessions
                                  (,@idle (:id "run" :title "Running now" :alive t :activity "running")
                                   (:id "ask" :title "Permission" :alive t :activity "waiting-permission")))))))))
     (zerostack-board--render snapshot)
     (should (string-match-p "busy-tree" (buffer-string)))
     (should (string-match-p "Running now" (buffer-string)))
     (should (string-match-p "Permission" (buffer-string)))
     (should (string-match-p "Idle5" (buffer-string)))
     (should-not (string-match-p "Idle6" (buffer-string)))
     (should-not (string-match-p "branch6" (buffer-string)))
     (should (= 2 (how-many "1 remaining" (point-min) (point-max))))
     (zerostack-board--set-session-limit "worktree:/busy" 10)
     (zerostack-board--render snapshot)
     (should (string-match-p "Idle6" (buffer-string))))))

(ert-deftest zerostack-test-board-waiting-child-prevents-collapse ()
  (zerostack-test--with-board-buffer
   (zerostack-board--render
    '(zerostack-board :projects
      ((:name "repo" :path "/repo" :worktrees
        ((:path "/repo" :sessions
          ((:id "parent" :title "Parent session")
           (:id "child" :parent-session-id "parent" :title "Waiting child"
            :alive t :activity "waiting-input"))))))))
   (should (string-match-p "Parent session" (buffer-string)))
   (should (string-match-p "Waiting child" (buffer-string)))))

(ert-deftest zerostack-test-board-paginates-session-lists ()
  (zerostack-test--with-board-buffer
   (let* ((sessions (list
                     (zerostack-test--session-plist "session-live" "Live first" "2026-06-14T00:00:00Z" t)
                     (zerostack-test--session-plist "session-live-2" "Live second" "2026-06-13T12:00:00Z" t)
                     (zerostack-test--session-plist "session-1" "Recent one" "2026-06-13T00:00:00Z")
                     (zerostack-test--session-plist "session-2" "Recent two" "2026-06-12T00:00:00Z")
                     (zerostack-test--session-plist "session-3" "Recent three" "2026-06-11T00:00:00Z")
                     (zerostack-test--session-plist "session-4" "Recent four" "2026-06-10T00:00:00Z")
                     (zerostack-test--session-plist "session-5" "Hidden five" "2026-06-09T00:00:00Z")
                     (zerostack-test--session-plist "session-6" "Hidden six" "2026-06-08T00:00:00Z")))
          (snapshot `(zerostack-board
                      :version 1
                      :projects
                      ((:name "many-repo"
                              :path "/repo/many"
                              :repo "/repo/many/.git"
                              :alive t
                              :updated-at "2026-06-14T00:00:00Z"
                              :worktrees
                              ((:path "/repo/many"
				      :branch "main"
				      :description "many sessions"
				      :alive t
				      :sessions ,sessions))))
                      :loose-workspaces nil)))
     (zerostack-test--expand-project "/repo/many")
     (setq-local zerostack-board--snapshot snapshot)
     (zerostack-board--render snapshot)
     (let ((text (buffer-string)))
       (should (string-match-p "Live first" text))
       (should (string-match-p "Recent three" text))
       (should-not (string-match-p "Recent four" text))
       (should-not (string-match-p "Hidden five" text))
       (should (string-match-p "show 5 more (3 remaining)" text))
       (should (< (string-match "many/" text)
                  (string-match "Recent one" text))))
     (goto-char (point-min))
     (search-forward "show 5 more")
     (zerostack-board-open-at-point)
     (let ((text (buffer-string)))
       (should (string-match-p "Hidden five" text))
       (should (string-match-p "Hidden six" text))
       (should-not (string-match-p "show 5 more" text))))))

(ert-deftest zerostack-test-board-single-active-workspace-colors-entire-workspace-row ()
  (zerostack-test--with-board-buffer
   (let* ((session (zerostack-test--session-plist "workspace-live" "Live workspace session" "2026-06-14T00:00:00Z" t))
          (snapshot `(zerostack-board
                      :version 1
                      :projects nil
                      :loose-workspaces
                      ((:path "/nongit/single" :alive t :sessions (,session))))))
     (cl-letf (((symbol-function 'zerostack-board--relative-time)
                (lambda (_) "2h ago")))
       (zerostack-board--render snapshot))
     (goto-char (point-min))
     (search-forward "* workspace")
     (should (eq (get-text-property (point) 'face)
                 'zerostack-board-alive-face))
     (search-forward "single/")
     (should (eq (get-text-property (1- (point)) 'face)
                 'zerostack-board-alive-face))
     (should (string-match-p "workspace  single/  2h ago  (1/1%)" (buffer-string)))
     (should-not (string-match-p "/nongit/single" (buffer-string)))
     (should-not (string-match-p "Live workspace session" (buffer-string))))))

(ert-deftest zerostack-test-board-single-active-worktree-colors-entire-worktree-row ()
  (zerostack-test--with-board-buffer
   (let* ((session (zerostack-test--session-plist "worktree-live" "Live worktree session" "2026-06-14T00:00:00Z" t))
          (snapshot `(zerostack-board
                      :version 1
                      :projects
                      ((:path "/repo" :repo "/repo" :name "repo" :alive t
                              :worktrees ((:path "/repo/wt" :branch "main" :description "main work"
						 :alive t :sessions (,session)))))
                      :loose-workspaces nil)))
     (zerostack-test--expand-project "/repo")
     (cl-letf (((symbol-function 'zerostack-board--relative-time)
                (lambda (_) "2h ago")))
       (zerostack-board--render snapshot))
     (goto-char (point-min))
     (search-forward "main work")
     (should (eq (get-text-property (1- (point)) 'face)
                 'zerostack-board-alive-face))
     (search-forward "wt/")
     (should (eq (get-text-property (1- (point)) 'face)
                 'zerostack-board-alive-face))
     (should (string-match-p "main work  main  wt/  2h ago  (1/1%)" (buffer-string)))
     (should-not (string-match-p "/repo/wt" (buffer-string)))
     (should-not (string-match-p "Live worktree session" (buffer-string))))))

(ert-deftest zerostack-test-board-single-active-project-collapses-workspace-row ()
  (zerostack-test--with-board-buffer
   (let* ((live-session (zerostack-test--session-plist "project-live" "Live project session" "2026-06-14T00:00:00Z" t))
          (old-session (zerostack-test--session-plist "project-old" "Old project session" "2026-06-13T00:00:00Z" nil))
          (snapshot `(zerostack-board
                      :version 1
                      :projects
                      ((:path "/repo" :repo "/repo" :name "repo" :alive t
                              :worktrees ((:path "/repo/live" :branch "live" :description "live work"
						 :alive t :sessions (,live-session ,old-session))
					  (:path "/repo/old" :branch "old" :description "old work"
						 :alive nil :sessions nil)
					  (:path "/repo/old2" :branch "old2" :description "old work 2"
						 :alive nil :sessions nil)
					  (:path "/repo/old3" :branch "old3" :description "old work 3"
						 :alive nil :sessions nil)
					  (:path "/repo/old4" :branch "old4" :description "old work 4"
						 :alive nil :sessions nil)
					  (:path "/repo/old5" :branch "old5" :description "old work 5"
						 :alive nil :sessions nil))))
                      :loose-workspaces nil)))
     (setq-local zerostack-board--snapshot snapshot)
     (zerostack-board--render snapshot)
     (let ((text (buffer-string)))
       (should (string-match-p "project repo  /repo  \\+ show 5 more" text))
       (should-not (string-match-p "live work" text))
       (should-not (string-match-p "Live project session" text)))
     (goto-char (point-min))
     (search-forward "project repo")
     (should (eq (get-text-property (1- (point)) 'face)
                 'zerostack-board-alive-face))
     (search-forward "show 5 more")
     (zerostack-board-open-at-point)
     (let ((text (buffer-string)))
       (should (string-match-p "live work" text))
       (should (string-match-p "old work" text))
       (should (string-match-p "live work  live  live/.*(1/1%).*\\+ show 5 more" text))
       (should-not (string-match-p "live/  /repo/live" text))
       (should-not (string-match-p "Live project session" text))
       (should-not (string-match-p "project repo  /repo  \\+ show 5 more" text))))))

(ert-deftest zerostack-test-board-single-active-workspace-load-more-is-inline ()
  (zerostack-test--with-board-buffer
   (let* ((sessions (list
                     (zerostack-test--session-plist "workspace-live" "Live first" "2026-06-14T00:00:00Z" t)
                     (zerostack-test--session-plist "workspace-1" "Recent one" "2026-06-13T00:00:00Z")
                     (zerostack-test--session-plist "workspace-2" "Recent two" "2026-06-12T00:00:00Z")
                     (zerostack-test--session-plist "workspace-3" "Recent three" "2026-06-11T00:00:00Z")
                     (zerostack-test--session-plist "workspace-4" "Recent four" "2026-06-10T00:00:00Z")
                     (zerostack-test--session-plist "workspace-5" "Hidden five" "2026-06-09T00:00:00Z")
                     (zerostack-test--session-plist "workspace-6" "Hidden six" "2026-06-08T00:00:00Z")))
          (snapshot `(zerostack-board
                      :version 1
                      :projects nil
                      :loose-workspaces
                      ((:path "/nongit/many" :alive t :sessions ,sessions)))))
     (setq-local zerostack-board--snapshot snapshot)
     (zerostack-board--render snapshot)
     (let ((text (buffer-string)))
       (should (string-match-p "workspace  many/.*(1/1%).*\\+ show 5 more" text))
       (should-not (string-match-p "workspace  many/  /nongit/many" text))
       (should-not (string-match-p "Recent one" text))
       (should-not (string-match-p "^    + show 5 more" text))
       (should-not (string-match-p "Hidden five" text)))
     (goto-char (point-min))
     (search-forward "show 5 more")
     (let ((item (get-text-property (point) 'zerostack-board-item)))
       (should (eq (plist-get item :type) 'load-more)))
     (zerostack-board-open-at-point)
     (let ((text (buffer-string)))
       (should (string-match-p "Recent one" text))
       (should-not (string-match-p "Hidden five" text))
       (should (string-match-p (regexp-quote "    + show 5 more") text))
       (should-not (string-match-p "workspace  many/.*\\+ show 5 more" text))))))

(ert-deftest zerostack-test-board-renders-pinned-directory ()
  (let* ((dir (make-temp-file "zerostack-pinned" t))
         (zerostack-board-directories (list dir)))
    (unwind-protect
        (zerostack-test--with-board-buffer
         (zerostack-board--render
          '(zerostack-board :version 1 :projects nil :loose-workspaces nil))
         (let ((text (buffer-string))
               (normalized (zerostack-board--normalize-directory dir)))
           (should (string-match-p "other workspaces" text))
           (should (string-match-p (regexp-quote (zerostack-board--path-marker normalized)) text))
           (should-not (string-match-p (regexp-quote normalized) text))
           (should-not (string-match-p "no saved sessions" text))))
      (delete-directory dir t))))

(ert-deftest zerostack-test-board-dedupes-pinned-directories-from-snapshot ()
  (let ((zerostack-board-directories '("/nongit/work/" "/repo/live-wt" "/new/work")))
    (let ((pinned (zerostack-board--pinned-workspaces zerostack-test--board-snapshot)))
      (should (equal (mapcar (lambda (workspace) (plist-get workspace :path)) pinned)
                     '("/new/work")))
      (should (zerostack-board--snapshot-has-directory-p
               zerostack-test--board-snapshot "/repo/live-wt/")))))

(ert-deftest zerostack-test-board-add-current-directory-uses-projectile-root ()
  (let* ((dir (make-temp-file "zerostack-projectile" t))
         (zerostack-board-buffer-name " *zerostack-board-add-test*")
         (zerostack-board-directories nil))
    (unwind-protect
        (cl-letf (((symbol-function 'projectile-project-root)
                   (lambda () dir))
                  ((symbol-function 'zerostack-board--fetch)
                   (lambda ()
                     '(zerostack-board :version 1 :projects nil :loose-workspaces nil)))
                  ((symbol-function 'pop-to-buffer)
                   (lambda (buffer &rest _) buffer)))
          (zerostack-board-add-current-directory)
          (should (equal zerostack-board-directories
                         (list (zerostack-board--normalize-directory dir))))
          (with-current-buffer zerostack-board-buffer-name
            (let ((text (buffer-string))
                  (normalized (zerostack-board--normalize-directory dir)))
              (should (string-match-p
                       (regexp-quote (zerostack-board--path-marker normalized))
                       text))
              (should-not (string-match-p (regexp-quote normalized) text)))))
      (when (get-buffer zerostack-board-buffer-name)
        (kill-buffer zerostack-board-buffer-name))
      (delete-directory dir t))))

(ert-deftest zerostack-test-board-add-current-directory-from-remote-buffer ()
  (let* ((zerostack-board-buffer-name " *zerostack-board-remote-add-test*")
         (zerostack-board-directories nil)
         (default-directory "/ssh:lab:/srv/app/")
         fetched popped)
    (unwind-protect
        (cl-letf (((symbol-function 'projectile-project-root)
                   (lambda (&rest _)
                     (error "should not resolve a remote project root")))
                  ((symbol-function 'zerostack-board--fetch)
                   (lambda ()
                     (setq fetched default-directory)
                     '(zerostack-board :version 1 :projects nil :loose-workspaces nil)))
                  ((symbol-function 'pop-to-buffer)
                   (lambda (buffer &rest _) (setq popped buffer) buffer)))
          (zerostack-board-add-current-directory)
          (should (null zerostack-board-directories))
          (should (and fetched (not (file-remote-p fetched))))
          (should (bufferp popped))
          (with-current-buffer popped
            (should (derived-mode-p 'zerostack-board-mode))
            (should-not (file-remote-p default-directory))))
      (when (get-buffer zerostack-board-buffer-name)
        (kill-buffer zerostack-board-buffer-name)))))

(ert-deftest zerostack-test-global-board-keybind ()
  (should (eq (lookup-key zerostack-global-mode-map (kbd "C-c z"))
              #'zerostack-board-add-current-directory)))


(ert-deftest zerostack-test-board-create-session-from-pinned-workspace ()
  (let* ((dir (make-temp-file "zerostack-pinned-session" t))
         (zerostack-board-directories (list dir)))
    (unwind-protect
        (zerostack-test--with-board-buffer
         (zerostack-board--render
          '(zerostack-board :version 1 :projects nil :loose-workspaces nil))
         (let (started start-directory)
           (cl-letf (((symbol-function 'zerostack)
                      (lambda (args &rest _)
                        (setq started args)
                        (setq start-directory default-directory))))
             (goto-char (point-min))
             (search-forward (file-name-nondirectory dir))
             (beginning-of-line)
             (zerostack-board-create-at-point)
             (should (equal started nil))
             (should (equal start-directory (file-name-as-directory
                                             (zerostack-board--normalize-directory dir)))))))
      (delete-directory dir t))))

(ert-deftest zerostack-test-board-refresh-preserves-cursor-position ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (setq-local zerostack-board--fetch-function
               (lambda () zerostack-test--board-snapshot))
   (zerostack-board-refresh)
   (goto-char (point-min))
   (search-forward "feature work")
   (let ((line (line-number-at-pos))
         (column (current-column)))
     (zerostack-board-refresh)
     (should (= (line-number-at-pos) line))
     (should (= (current-column) column))
     (should (looking-back "feature work" (line-beginning-position))))))

(ert-deftest zerostack-test-board-open-session-actions ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (zerostack-board--render zerostack-test--board-snapshot)
   (let (connected connected-title connected-cwd connected-worktree connected-session
                   started started-title started-cwd started-worktree started-session)
     (cl-letf (((symbol-function 'zerostack-connect)
                (lambda (socket &optional title cwd worktree session-id)
                  (setq connected socket
                        connected-title title
                        connected-cwd cwd
                        connected-worktree worktree
                        connected-session session-id)))
               ((symbol-function 'zerostack)
                (lambda (args &optional title cwd worktree session-id)
                  (setq started args
                        started-title title
                        started-cwd cwd
                        started-worktree worktree
                        started-session session-id))))
       (goto-char (point-min))
       (search-forward "live-wt/")
       (beginning-of-line)
       (zerostack-board-open-at-point)
       (should (equal connected "/tmp/live.sock"))
       (should (equal connected-title "Live session"))
       (should (equal connected-cwd "/repo/live-wt"))
       (should (equal connected-worktree "/repo/live-wt"))
       (should (equal connected-session "live-session"))

       (zerostack-board--set-session-limit "worktree:/repo/live-wt" 5)
       (zerostack-board--render zerostack-test--board-snapshot)
       (goto-char (point-min))
       (search-forward "Dead session")
       (beginning-of-line)
       (zerostack-board-open-at-point)
       (should (equal started '("--session" "dead-session")))
       (should (equal started-title "Dead session"))
       (should (equal started-cwd "/repo/live-wt"))
       (should (equal started-worktree "/repo/live-wt"))
       (should (equal started-session "dead-session"))))))

(ert-deftest zerostack-test-board-open-live-session-uses-chat-buffer ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (zerostack-board--render zerostack-test--board-snapshot)
   (let ((board-buffer (current-buffer))
         connected-socket chat-buffer popped-buffer)
     (cl-letf (((symbol-function 'zerostack--connect-buffer)
                (lambda (socket)
                  (setq connected-socket socket)
                  (setq chat-buffer (current-buffer))))
               ((symbol-function 'pop-to-buffer)
                (lambda (buffer &rest _)
                  (setq popped-buffer buffer)
                  buffer)))
       (goto-char (point-min))
       (search-forward "live-wt/")
       (beginning-of-line)
       (unwind-protect
           (let ((result (zerostack-board-open-at-point)))
             (should (equal connected-socket "/tmp/live.sock"))
             (should (buffer-live-p chat-buffer))
             (should (eq result chat-buffer))
             (should (eq popped-buffer chat-buffer))
             (should-not (eq board-buffer chat-buffer))
             (should (buffer-local-value 'zerostack--input-marker chat-buffer))
             (should (string-match-p "\\*zerostack: Live session @ live-wt"
                                     (buffer-name chat-buffer)))
             (should (derived-mode-p 'zerostack-board-mode)))
         (when (buffer-live-p chat-buffer)
           (kill-buffer chat-buffer)))))))

(ert-deftest zerostack-test-session-metadata-updates-default-directory ()
  (let* ((root (make-temp-file "zerostack-root" t))
         (subdir (expand-file-name "subdir" root)))
    (unwind-protect
        (progn
          (make-directory subdir)
          (zerostack-test--with-buffer
           (let ((default-directory temporary-file-directory))
             (zerostack--set-session-metadata "Title" subdir root)
             (should (equal default-directory (file-name-as-directory root))))))
      (delete-directory root t))))

(ert-deftest zerostack-test-session-metadata-ignores_missing_default_directory ()
  (zerostack-test--with-buffer
   (let ((default-directory temporary-file-directory))
     (zerostack--set-session-metadata "Title" "/no/such/cwd" "/no/such/root")
     (should (equal default-directory temporary-file-directory)))))

(ert-deftest zerostack-test-connect-reuses-buffer-for-session ()
  (let (connected popped)
    (cl-letf (((symbol-function 'zerostack--connect-buffer)
               (lambda (socket)
                 (push (cons (current-buffer) socket) connected)
                 (setq zerostack--socket socket)))
              ((symbol-function 'pop-to-buffer)
               (lambda (buffer &rest _)
                 (setq popped buffer)
                 buffer)))
      (let ((buffer (zerostack-connect "/tmp/live.sock"
                                       "Live session"
                                       "/repo/live-wt"
                                       "/repo/live-wt"
                                       "live-session")))
        (unwind-protect
            (let ((again (zerostack-connect "/tmp/live.sock"
                                            "Live session"
                                            "/repo/live-wt"
                                            "/repo/live-wt"
                                            "live-session")))
              (should (eq again buffer))
              (should (eq popped buffer))
              (should (= (length (delete-dups (mapcar #'car connected))) 1))
              (should (equal (buffer-local-value 'zerostack--session buffer)
                             "live-session")))
          (when (buffer-live-p buffer)
            (kill-buffer buffer)))))))

(ert-deftest zerostack-test-start-reuses-buffer-for-session-arg ()
  (let (starts popped)
    (cl-letf (((symbol-function 'zerostack--start-server)
               (lambda (args)
                 (push (cons (current-buffer) args) starts)))
              ((symbol-function 'pop-to-buffer)
               (lambda (buffer &rest _)
                 (setq popped buffer)
                 buffer)))
      (let ((buffer (zerostack '("--session" "dead-session")
                               "Dead session"
                               "/repo/live-wt"
                               "/repo/live-wt")))
        (unwind-protect
            (let ((again (zerostack '("--session" "dead-session")
                                    "Dead session"
                                    "/repo/live-wt"
                                    "/repo/live-wt")))
              (should (eq again buffer))
              (should (eq popped buffer))
              (should (= (length (delete-dups (mapcar #'car starts))) 1))
              (should (equal (buffer-local-value 'zerostack--session buffer)
                             "dead-session")))
          (when (buffer-live-p buffer)
            (kill-buffer buffer)))))))

(ert-deftest zerostack-test-open-server-log-opens-local-stderr-buffer ()
  (zerostack-test--with-buffer
   (let ((stderr-buffer (generate-new-buffer " *zerostack-log-test*"))
         (process (start-process "zerostack-log-test" nil "true"))
         opened)
     (unwind-protect
         (progn
           (process-put process 'zerostack-stderr-buffer stderr-buffer)
           (setq zerostack--server-process process)
           (cl-letf (((symbol-function 'pop-to-buffer)
                      (lambda (buffer &rest _) (setq opened buffer))))
             (zerostack-open-server-log))
           (should (eq opened stderr-buffer)))
       (when (process-live-p process)
         (delete-process process))
       (when (buffer-live-p stderr-buffer)
         (kill-buffer stderr-buffer))))))

(ert-deftest zerostack-test-startup-error-surfaces-stderr ()
  (let ((script (make-temp-file "zerostack-fail" nil nil
                                "#!/bin/sh\nprintf '%s\n' 'Error: missing key' >&2\nexit 1\n"))
        (zerostack-notice-timeout 5.0)
        process
        stderr-buffer)
    (set-file-modes script #o700)
    (unwind-protect
        (zerostack-test--with-buffer
         (let ((zerostack-command script))
           (zerostack--start-server nil)
           (setq process zerostack--server-process)
           (setq stderr-buffer (process-get process 'zerostack-stderr-buffer))
           (zerostack-test--wait-until
            (lambda ()
              (and (not (process-live-p process))
                   (not zerostack--startup-timer)
                   zerostack--notice
                   (string-match-p "Error: missing key" zerostack--notice))))
           (should (string-match-p "server .*Error: missing key" zerostack--notice))
           (should (equal zerostack--last-notice zerostack--notice))
           (should-not zerostack--status)
           (should-not zerostack--startup-timer)
           (should-not zerostack--server-process)))
      (when (and process (process-live-p process))
        (delete-process process))
      (when (buffer-live-p stderr-buffer)
        (kill-buffer stderr-buffer))
      (delete-file script))))

(ert-deftest zerostack-test-ready-removes-stale-duplicate-session-buffer ()
  (let ((stale (generate-new-buffer " *zerostack-stale*"))
        (current (generate-new-buffer " *zerostack-current*")))
    (unwind-protect
        (progn
          (with-current-buffer stale
            (zerostack-mode)
            (setq zerostack--session "same-session"))
          (with-current-buffer current
            (zerostack-mode)
            (zerostack--handle-ready
             '(:protocol 1 :session "same-session" :pid 123 :socket "/tmp/same.sock"))
            (should (equal zerostack--session "same-session")))
          (should-not (buffer-live-p stale))
          (should (buffer-live-p current)))
      (when (buffer-live-p stale)
        (kill-buffer stale))
      (when (buffer-live-p current)
        (kill-buffer current)))))

(ert-deftest zerostack-test-board-create-actions ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (zerostack-board--render zerostack-test--board-snapshot)
   (let (git-calls refreshed started started-called start-directory read-answers)
     (setq read-answers '("feature/new-board" "Created from board"))
     (cl-letf (((symbol-function 'read-string)
                (lambda (&rest _)
                  (pop read-answers)))
               ((symbol-function 'read-file-name)
                (lambda (_prompt _dir default &rest _)
                  default))
               ((symbol-function 'zerostack-board--call-git)
                (lambda (dir &rest args)
                  (push (cons dir args) git-calls)
                  (when (equal args '("rev-parse" "--git-common-dir"))
                    ".git\n")))
               ((symbol-function 'zerostack-board-refresh)
                (lambda () (setq refreshed t)))
               ((symbol-function 'file-directory-p)
                (lambda (path) (member path '("/repo/live-wt" "/repo/live"))))
               ((symbol-function 'zerostack)
                (lambda (args)
                  (setq started-called t)
                  (setq started args)
                  (setq start-directory default-directory))))
       (goto-char (point-min))
       (search-forward "project live-repo")
       (beginning-of-line)
       (zerostack-board-create-at-point)
       (should refreshed)
       (should (member '("/repo/live" "worktree" "add" "-b" "feature/new-board"
                         "/repo/live_feature-new-board" "origin/HEAD")
                       git-calls))
       (should (member '("/repo/live" "config" "branch.feature/new-board.description" "Created from board")
                       git-calls))

       (goto-char (point-min))
       (search-forward "feature work")
       (beginning-of-line)
       (zerostack-board-create-at-point)
       (should started-called)
       (should (equal started nil))
       (should (equal start-directory "/repo/live-wt/"))))))

(ert-deftest zerostack-test-board-workspace-hooks ()
  (let ((project '(:path "/repo/live"))
        read-answers prepare hydrate git-calls refreshed)
    (setq read-answers '("feature/hooked" ""))
    (cl-letf (((symbol-function 'read-string)
               (lambda (&rest _) (pop read-answers)))
              ((symbol-function 'read-file-name)
               (lambda (_prompt _dir default &rest _) default))
              ((symbol-function 'zerostack-board--git-common-dir)
               (lambda (_) "/repo/live/.git"))
              ((symbol-function 'file-regular-p) (lambda (_) t))
              ((symbol-function 'zerostack-board--run-workspace-prepare)
               (lambda (&rest args) (setq prepare args)))
              ((symbol-function 'zerostack-board--run-workspace-hydrate)
               (lambda (&rest args) (setq hydrate args)))
              ((symbol-function 'zerostack-board--call-git)
               (lambda (dir &rest args) (push (cons dir args) git-calls)))
              ((symbol-function 'zerostack-board-refresh)
               (lambda () (setq refreshed t))))
      (zerostack-board--create-worktree project)
      (should refreshed)
      (should (equal prepare
                     '("/repo/live/.git/zerostack/workspace" "/repo/live"
                       "/repo/live_feature-hooked" "feature/hooked"
                       "/repo/live/.git")))
      (should (equal hydrate prepare))
      (should (member '("/repo/live" "worktree" "add" "-b" "feature/hooked"
                        "/repo/live_feature-hooked" "origin/HEAD")
                      git-calls)))))

(ert-deftest zerostack-test-board-workspace-prepare-failure ()
  (cl-letf (((symbol-function 'process-file)
             (lambda (&rest _)
               (insert "prepare failed")
               7)))
    (should-error
     (zerostack-board--run-workspace-prepare
      "/repo/.git/zerostack/workspace" "/repo" "/worktree" "feature"
      "/repo/.git")
     :type 'user-error)))

(ert-deftest zerostack-test-board-workspace-prepare-exports-environment ()
  (let ((hook (make-temp-file "zerostack-workspace-hook"))
        (output (make-temp-file "zerostack-workspace-output")))
    (unwind-protect
        (progn
          (with-temp-file hook
            (insert
             (format
              "prepare() { printf '%%s|%%s|%%s|%%s|%%s' \"$ZEROSTACK_WORKSPACE_PHASE\" \"$ZEROSTACK_REPO_ROOT\" \"$ZEROSTACK_WORKTREE_PATH\" \"$ZEROSTACK_WORKTREE_NAME\" \"$ZEROSTACK_GIT_COMMON_DIR\" > %s; }\n"
              (shell-quote-argument output))))
          (zerostack-board--run-workspace-prepare
           hook "/tmp" "/tmp/worktree" "feature" "/tmp/.git")
          (with-temp-buffer
            (insert-file-contents output)
            (should (equal (buffer-string)
                           "prepare|/tmp|/tmp/worktree|feature|/tmp/.git"))))
      (delete-file hook)
      (delete-file output))))

(ert-deftest zerostack-test-board-workspace-hydrate-is-async ()
  (let (captured-command captured-buffer captured-directory)
    (cl-letf (((symbol-function 'async-shell-command)
               (lambda (command buffer &rest _)
                 (setq captured-command command
                       captured-buffer buffer
                       captured-directory default-directory)
                 (get-buffer-create buffer))))
      (zerostack-board--run-workspace-hydrate
       "/repo/.git/zerostack/workspace" "/repo" "/worktree" "feature"
       "/repo/.git")
      (should (string-match-p "bash.*hydrate" captured-command))
      (should (equal captured-buffer "*zerostack hydrate: feature*"))
      (should (equal captured-directory "/worktree/"))
      (should (string-match-p "ZEROSTACK_WORKSPACE_PHASE" captured-command))
      (with-current-buffer captured-buffer
        (should (string-prefix-p "$ " (buffer-string))))
      (kill-buffer captured-buffer))))

(ert-deftest zerostack-test-rerun-hydrate-from-chat ()
  (zerostack-test--with-buffer
   (let (hydrate)
     (setq zerostack--worktree-dir "/worktree/")
     (cl-letf (((symbol-function 'file-truename) #'identity)
               ((symbol-function 'zerostack-board--git-common-dir)
                (lambda (_) "/repo/.git"))
               ((symbol-function 'zerostack-board--main-worktree)
                (lambda (_) "/repo"))
               ((symbol-function 'zerostack-board--call-git)
                (lambda (_dir &rest args)
                  (when (equal args '("branch" "--show-current"))
                    "feature\n")))
               ((symbol-function 'file-regular-p) (lambda (_) t))
               ((symbol-function 'zerostack-board--run-workspace-hydrate)
                (lambda (&rest args) (setq hydrate args))))
       (zerostack-rerun-hydrate)
       (should (equal hydrate
                      '("/repo/.git/zerostack/workspace" "/repo" "/worktree/"
                        "feature" "/repo/.git")))))))

(ert-deftest zerostack-test-board-trash-actions ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (zerostack-board--render zerostack-test--board-snapshot)
   (let ((process-environment (cons "ZS_DATA_DIR=/data" process-environment))
         trashed git-calls deleted-sessions refreshes)
     (cl-letf (((symbol-function 'yes-or-no-p) (lambda (&rest _) t))
               ((symbol-function 'file-directory-p)
                (lambda (path) (member path '("/repo/live-wt" "/repo/live"))))
               ((symbol-function 'file-exists-p)
                (lambda (path) (equal path "/data/sessions/dead-session.json")))
               ((symbol-function 'zerostack-board--trash-path)
                (lambda (path) (push path trashed)))
               ((symbol-function 'zerostack-board--call-git)
                (lambda (dir &rest args)
                  (push (cons dir args) git-calls)))
               ((symbol-function 'zerostack-board--delete-session-id)
                (lambda (id) (push id deleted-sessions)))
               ((symbol-function 'zerostack-board-refresh)
                (lambda () (setq refreshes (1+ (or refreshes 0))))))
       (goto-char (point-min))
       (search-forward "feature work")
       (beginning-of-line)
       (zerostack-board-trash-at-point)
       (should (member "/repo/live-wt" trashed))
       (should (member '("/repo/live" "worktree" "prune") git-calls))

       (zerostack-board--set-session-limit "worktree:/repo/live-wt" 5)
       (zerostack-board--render zerostack-test--board-snapshot)
       (goto-char (point-min))
       (search-forward "Dead session")
       (beginning-of-line)
       (zerostack-board-trash-at-point)
       (should (member "dead-session" deleted-sessions))
       (should-not (member "/data/sessions/dead-session.json" trashed))
       (should (= refreshes 2))))))

(ert-deftest zerostack-test-board-set-branch-description ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (zerostack-board--render zerostack-test--board-snapshot)
   (let (git-calls refreshed)
     (cl-letf (((symbol-function 'read-string) (lambda (&rest _) "new description"))
               ((symbol-function 'zerostack-board--call-git)
                (lambda (dir &rest args)
                  (push (cons dir args) git-calls)))
               ((symbol-function 'zerostack-board-refresh)
                (lambda () (setq refreshed t))))
       (goto-char (point-min))
       (search-forward "feature work")
       (beginning-of-line)
       (zerostack-board-set-description-at-point)
       (should (equal git-calls
                      '(("/repo/live" "config" "branch.feature.description" "new description"))))
       (should refreshed)))))

(ert-deftest zerostack-test-board-stop-live-session ()
  (zerostack-test--with-board-buffer
   (zerostack-test--expand-project "/repo/live")
   (zerostack-board--render zerostack-test--board-snapshot)
   (let ((chat-buffer (generate-new-buffer " *zerostack-live-session*"))
         signals refreshed)
     (unwind-protect
         (progn
           (with-current-buffer chat-buffer
             (zerostack-mode)
             (setq zerostack--session "live-session")
             (setq zerostack--socket "/tmp/live.sock"))
           (cl-letf (((symbol-function 'yes-or-no-p) (lambda (&rest _) t))
                     ((symbol-function 'signal-process)
                      (lambda (pid signal) (push (list pid signal) signals)))
                     ((symbol-function 'run-at-time)
                      (lambda (&rest args)
                        (let ((fn (nth 2 args))
                              (buffer (nth 3 args)))
                          (with-current-buffer buffer
                            (funcall fn buffer)))))
                     ((symbol-function 'zerostack-board-refresh)
                      (lambda () (setq refreshed t))))
             (goto-char (point-min))
             (search-forward "live-wt/")
             (beginning-of-line)
             (zerostack-board-stop-at-point)
             (should (equal signals '((123 term))))
             (should-not (buffer-live-p chat-buffer))
             (should refreshed)))
       (when (buffer-live-p chat-buffer)
         (kill-buffer chat-buffer))))))

(ert-deftest zerostack-test-board-default-provider-model-actions ()
  (zerostack-test--with-board-buffer
   (let ((choices '("openai-codex" "gpt-5.5" "openrouter"))
         calls
         (refreshes 0))
     (setq-local zerostack-board--snapshot zerostack-test--board-snapshot)
     (cl-letf (((symbol-function 'completing-read)
                (lambda (&rest _) (pop choices)))
               ((symbol-function 'zerostack--read-subagent-models)
                (lambda (&rest _) '("deepseek-v4-pro" "gpt-5.5")))
               ((symbol-function 'zerostack-board-refresh)
                (lambda () (cl-incf refreshes))))
       (let ((zerostack--config-command-function
              (lambda (&rest args)
                (push args calls)
                (pcase args
                  ('("providers") "anthropic\nopenai-codex\nopenrouter\n")
                  ('("models") "gpt-5.5\ngpt-5.1\n")
                  ('("models" "openrouter") "deepseek/deepseek-chat-v3.1\n")
                  ('("set-provider" "openai-codex") "provider openai-codex\nmodel gpt-5.5\n")
                  ('("set-model" "gpt-5.5") "provider openai-codex\nmodel gpt-5.5\n")
                  ('("set-subagent-provider" "openrouter") "subagent_provider openrouter\nsubagent_model deepseek/deepseek-chat-v3.1\n")
                  ('("set-subagents" "false") "subagents_enabled false\n")
                  ('("set-subagent-models" "deepseek-v4-pro" "gpt-5.5") "subagent_models deepseek-v4-pro,gpt-5.5\n")
                  (_ (error "unexpected config args: %S" args))))))
         (zerostack-board-set-default-provider)
         (zerostack-board-set-default-model)
         (zerostack-board-set-default-subagent-provider)
         (zerostack-board-set-default-subagent-models)
         (zerostack-board-set-default-subagents)))
     (should (equal (nreverse calls)
                    '(("providers")
                      ("set-provider" "openai-codex")
                      ("models")
                      ("set-model" "gpt-5.5")
                      ("providers")
                      ("set-subagent-provider" "openrouter")
                      ("set-subagent-models" "deepseek-v4-pro" "gpt-5.5")
                      ("set-subagents" "false"))))
     (should (= refreshes 5)))))

(ert-deftest zerostack-test-board-renders-provider-model-buttons ()
  (zerostack-test--with-board-buffer
   (zerostack-board--render zerostack-test--board-snapshot)
   (goto-char (point-min))
   (should (search-forward "Main: " nil t))
   (should (search-forward "openai-codex" nil t))
   (should (search-forward " / " nil t))
   (should (search-forward "gpt-5.5" nil t))
   (should (search-forward "Subagents: " nil t))
   (should (search-forward "on" nil t))
   (should (search-forward "openrouter" nil t))
   (should (search-forward "models [deepseek-v4-pro, gpt-5.5]" nil t))))

(ert-deftest zerostack-test-board-effort-button-saves-and-clears-override ()
  (zerostack-test--with-board-buffer
   (let* ((zerostack-default-reasoning-effort nil)
          (zerostack-board--snapshot
           (append zerostack-test--board-snapshot
                   '(:reasoning-effort "medium" :reasoning-efforts ("medium" "high"))))
          (inherit "Use zerostack defaults")
          (choice "high")
          saved)
     (cl-letf (((symbol-function 'completing-read)
                (lambda (_prompt options _predicate require-match &rest _)
                  (should require-match)
                  (should (equal options (list inherit "medium" "high")))
                  choice))
               ((symbol-function 'customize-save-variable)
                (lambda (symbol value) (push value saved) (set symbol value)))
               ((symbol-function 'zerostack-board-refresh)
                (lambda () (zerostack-board--render zerostack-board--snapshot))))
       (zerostack-board-refresh)
       (goto-char (point-min))
       (should (search-forward "Main: openai-codex / gpt-5.5 / effort medium (config)" nil t))
       (backward-char)
       (should (button-at (point)))
       (call-interactively (key-binding (kbd "RET")))
       (should (equal saved '("high")))
       (goto-char (point-min))
       (should (search-forward "Main: openai-codex / gpt-5.5 / effort high\nSubagents:" nil t))
       (setq choice inherit)
       (goto-char (point-min))
       (search-forward "effort high")
       (push-button (button-at (1- (point))))
       (should (equal saved '(nil "high")))
       (goto-char (point-min))
       (should (search-forward "effort medium (config)" nil t))))))

(ert-deftest zerostack-test-board-effort-label-handles-model-without-effort ()
  (let ((zerostack-default-reasoning-effort nil))
    (should (equal (zerostack-board--reasoning-effort-label nil) "effort auto"))
    (should (equal (zerostack-board--reasoning-effort-label '(:reasoning-efforts nil))
                   "effort unsupported")))
  (let ((zerostack-default-reasoning-effort "high"))
    (should (equal (zerostack-board--reasoning-effort-label '(:reasoning-efforts ("low")))
                   "effort high (unsupported)"))))
(ert-deftest zerostack-test-html-theme-shared-by-preview-and-render ()
  (cl-letf (((symbol-function 'zerostack--html-data) #'identity)
            ((symbol-function 'color-values) (lambda (&rest _) '(65535 0 257)))
            ((symbol-function 'face-attribute) (lambda (&rest _) "Example Mono")))
    (dolist (render '(nil t))
      (let ((page (zerostack--html-url 1 "<p>Test</p>" nil render)))
        (should (string-match-p "--background:#ff0001" page))
        (should (string-match-p "--font-body:'Example Mono'" page))
        (should (string-match-p "--chart-6:" page))
        (should (< (string-match "body{margin:0}" page) (string-match "<p>Test" page)))))))

(ert-deftest zerostack-test-live-plan-fold-update-and-progress ()
  (zerostack-test--with-buffer
   (let ((line '(:message-index 8 :role tool-result :plan
                 ((:status "completed" :priority "high" :text "Check")
                  (:status "in_progress" :priority "high" :text "Run tests")))))
     (zerostack--replace-lines 0 (list line '(:text "Next")))
     (goto-char (point-min))
     (should (looking-at "▾  Plan   1/2"))
     (zerostack-plan-toggle)
     (should (looking-at "▸  Plan   1/2   Run tests"))
     (zerostack-plan-toggle)
     (zerostack--plan-scroll nil (point-max))
     (should (string-match-p "Run tests" zerostack--plan-progress))
     (zerostack--handle-event '(:type plan-row :lines
                                ((:message-index 8 :plan ((:text "Done" :status "completed" :priority "low"))))))
     (zerostack--plan-scroll nil (point-max))
     (should-not zerostack--plan-progress)
     (should (string-match-p "▸  Plan complete   1/1\nNext" (buffer-string)))
     (should (= (length zerostack--line-markers) 2))
     (goto-char (cadr zerostack--line-markers))
     (should (looking-at "Next")))))

(ert-deftest zerostack-test-html-controls-mode ()
  (zerostack-test--with-buffer
   (let ((zerostack--html-rows '((1 latest nil))) sent)
     (cl-letf (((symbol-function 'xwidget-at) (lambda (_) nil))
               ((symbol-function 'xwidget-live-p) (lambda (w) (eq w 'latest)))
               ((symbol-function 'xwidget-webkit-execute-script)
                (lambda (w js) (should (eq w 'latest)) (push js sent))))
       (zerostack-html-controls-mode 1)
       (should (string-match-p "first" (car sent)))
       (call-interactively (key-binding (kbd "TAB")))
       (should (string-match-p "next" (car sent)))
       (call-interactively (key-binding (kbd "<backtab>")))
       (should (string-match-p "previous" (car sent)))
       (dolist (key '("RET" "SPC"))
         (call-interactively (key-binding (kbd key)))
         (should (string-match-p "activate" (car sent))))
       (call-interactively (key-binding (kbd "S-<left>")))
       (should (string-match-p "-10" (car sent)))
       (call-interactively (key-binding (kbd "C-g")))
       (should (string-match-p "exit" (car sent)))
       (should-not zerostack-html-controls-mode)
       (should (eq (key-binding (kbd "RET")) 'zerostack-send-input))))))

(ert-deftest zerostack-test-html-webkit-disclosures ()
  (skip-unless (zerostack--html-capable-p))
  (with-temp-buffer
    (let ((widget (make-xwidget 'webkit "Controls test" 600 400))
          (deadline (+ (float-time) 8)))
      (unwind-protect
          (progn
            (xwidget-put widget 'callback #'ignore)
            (xwidget-webkit-goto-uri
             widget (zerostack--html-data
                     (concat zerostack--html-control-script
                             "<details><summary id='head'>More</summary><button id='inside'>X</button></details>
<button disabled>Disabled</button><input type='password'><div inert><button>Hidden</button></div>
<div tabindex='-1'>Skip</div><div role='switch' aria-disabled='true'>Skip</div>
<div role='tab' id='tab' onclick='this.remove()'>Tab</div><div tabindex='0' id='last'>Last</div>
<script>
const steps=['first','next','previous','activate','next','previous','activate','next','activate','previous','exit'];
const result=[];
addEventListener('message',()=>{
 const selected=document.querySelector('[data-zs-selected]');
 result.push((selected?.id||'-')+(document.querySelector('details').open?'+':''));
 if(steps.length)postMessage({zsControl:steps.shift()},'*');
 else document.title='done:'+result.join(',');
});
postMessage({zsControl:steps.shift()},'*');
</script>")))
            (while (and (< (float-time) deadline)
                        (not (string-prefix-p "done:" (or (xwidget-webkit-title widget) ""))))
              (sit-for 0.05))
            (should (equal (xwidget-webkit-title widget)
                           "done:head,tab,head,head+,inside+,head+,head,tab,-,last,-")))
        (xwidget-webkit-goto-uri widget "about:blank")))))

(ert-deftest zerostack-test-html-restore-visible-only-once ()
  (zerostack-test--with-buffer
   (save-window-excursion
     (switch-to-buffer (current-buffer))
     (let ((visible nil) loaded)
       (cl-letf (((symbol-function 'zerostack--html-capable-p) (lambda () t))
                 ((symbol-function 'zerostack--html-schedule-restore) #'ignore)
                 ((symbol-function 'pos-visible-in-window-p) (lambda (&rest _) visible))
                 ((symbol-function 'window-end) (lambda (&rest _) (point-max)))
                 ((symbol-function 'zerostack--html-create) (lambda (&rest _) 'test-widget))
                 ((symbol-function 'xwidget-webkit-goto-uri) (lambda (_ url) (push url loaded))))
         (zerostack--handle-event '(:type session-render :lines
                                    ((:text "[HTML] Chart" :html "<b>test</b>" :title "Chart" :message-index 3))))
         (zerostack--html-restore-visible (current-buffer))
         (should-not loaded)
         (setq visible t)
         (dotimes (_ 2) (zerostack--html-restore-visible (current-buffer)))
         (should (= (length loaded) 1))
         (should (equal (get-text-property (point-min) 'display) '(xwidget :xwidget test-widget)))
         (should (equal (cadar zerostack--html-rows) 'test-widget)))))))

(ert-deftest zerostack-test-html-fit-dynamic-height ()
  (let ((size '(900 331)) title changes callbacks updated)
    (cl-letf (((symbol-function 'xwidget-live-p) #'identity)
              ((symbol-function 'xwidget-webkit-title) (lambda (_) title))
              ((symbol-function 'run-at-time)
               (lambda (delay repeat callback)
                 (should (equal delay 0))
                 (should-not repeat)
                 (push callback callbacks)))
              ((symbol-function 'force-window-update) (lambda (buffer) (setq updated buffer)))
              ((symbol-function 'xwidget-get) (lambda (_ _) size))
              ((symbol-function 'xwidget-put) (lambda (_ _ value) (setq size value)))
              ((symbol-function 'xwidget-resize)
               (lambda (_ width height) (push (list width height) changes))))
      (dolist (report '("zs-height:792" "zs-height:792" "zs-height:966" "zs-height:500"
                        "zs-height:-1" "bad" "zs-height:999999"))
        (setq title report)
        (zerostack--html-fit 'widget))
      (let ((zerostack--html-expanded '(widget 900 4096)))
        (setq title "zs-height:200")
        (zerostack--html-fit 'widget))
      (should-not updated)
      (should (= (length callbacks) 4))
      (with-temp-buffer (funcall (car callbacks)))
      (should (eq updated (current-buffer)))
      (should (equal changes '((900 4096) (900 500) (900 966) (900 792)))))))

(ert-deftest zerostack-test-html-redisplay-sizing ()
  (zerostack-test--with-buffer
   (let ((zerostack--html-title-redisplay t) fitted)
     (cl-letf (((symbol-function 'zerostack--html-fit) (lambda (w) (push w fitted)))
               ((symbol-function 'xwidget-webkit-goto-uri) #'ignore))
       (zerostack--html-track 1 'first nil)
       (zerostack--html-track 2 'second nil :restored)
       (should-not zerostack--html-size-timer)
       (should (memq #'zerostack--html-fit-rows pre-redisplay-functions))
       (zerostack--html-fit-rows)
       (should (equal fitted '(first second)))
       (zerostack--clear-render-caches)
       (should-not (memq #'zerostack--html-fit-rows pre-redisplay-functions))))))

(ert-deftest zerostack-test-html-size-timer-cleanup ()
  (zerostack-test--with-buffer
   (let ((zerostack--html-title-redisplay nil))
     (zerostack--html-track 1 'first nil)
     (let ((timer zerostack--html-size-timer))
       (should (timerp timer))
       (zerostack--html-track 2 'second nil :restored)
       (should (eq timer zerostack--html-size-timer))
       (cl-letf (((symbol-function 'xwidget-webkit-goto-uri) #'ignore))
         (zerostack--clear-render-caches))
       (should-not zerostack--html-size-timer)))))

(ert-deftest zerostack-test-html-column-width ()
  (let ((zerostack--cols 90))
    (cl-letf (((symbol-function 'frame-char-width) (lambda () 9))
              ((symbol-function 'zerostack--html-data) #'identity))
      (should (string-match-p "max-width:810px" (zerostack--html-url 1 "test")))
      (should (string-match-p "max-width:360px" (zerostack--html-url 2 "test" nil nil 40))))))

(ert-deftest zerostack-test-html-capture-timing ()
  (cl-letf (((symbol-function 'zerostack--html-data) #'identity))
    (should (string-match-p (regexp-quote "},650));") (zerostack--html-url 1 "test")))
    (should (string-match-p (regexp-quote "},1450));") (zerostack--html-url 2 "test" 1450)))
    (should (string-match-p "const capture=false" (zerostack--html-url 3 "test" nil t)))
    (should-error (zerostack--html-url 4 "test" 5001))))

(ert-deftest zerostack-test-html-preview-report ()
  (should (default-value 'zerostack-enable-html))
  (should (equal (zerostack--html-report "{}\niVBORw==") '("{}" "iVBORw==")))
  (should (equal (zerostack--html-report "{}\n") '("{}" nil))))

(ert-deftest zerostack-test-html-can-be-disabled ()
  (zerostack-test--with-buffer
   (let ((zerostack-enable-html nil) sent)
     (setq zerostack--send-function (lambda (line) (push (read line) sent)))
     (zerostack-attach)
     (should-not (plist-get (cdr (assq 'attach sent)) :html))
     (zerostack--handle-event '(:type html_preview :request 9 :html "<p>Hello</p>"))
     (should (plist-get (cdar sent) :error)))))

(ert-deftest zerostack-test-html-render-with-or-without-preview ()
  (zerostack-test--with-buffer
   (let ((lines '((:text "calls [activity]" :message-index 2
                   :artifact (:kind activity-log :path "test"))))
         sent loaded poll widgets killed)
     (zerostack--replace-lines 0 lines)
     (cl-letf (((symbol-function 'zerostack--html-capable-p) (lambda () t))
               ((symbol-function 'make-xwidget)
                (lambda (&rest _) (push (make-symbol "widget") widgets) (car widgets)))
               ((symbol-function 'xwidget-put) #'ignore)
               ((symbol-function 'xwidget-live-p) (lambda (w) (memq w widgets)))
               ((symbol-function 'xwidget-webkit-title) (lambda (_) nil))
               ((symbol-function 'xwidget-at) (lambda (pos) (nth 2 (get-text-property pos 'display))))
               ((symbol-function 'xwidget-webkit-goto-uri) (lambda (_ url) (push url loaded)))
               ((symbol-function 'run-at-time) (lambda (_ _ callback) (setq poll callback) nil))
               ((symbol-function 'xwidget-webkit-execute-script)
                (lambda (_ _ callback) (funcall callback "{}")))
               ((symbol-function 'kill-xwidget) (lambda (w) (push w killed))))
       (setq zerostack--send-function (lambda (line) (push (read line) sent)))
       (zerostack--handle-event '(:type html_render :request 1 :html "direct"))
       (funcall poll)
       (should (plist-get (cdar sent) :result))
       (should-not killed)
       (should (= (length zerostack--html-rows) 1))
       (let ((before (buffer-string)))
         (zerostack--handle-event '(:type html_preview :request 2 :html "new"))
         (funcall poll)
         (should (equal-including-properties before (buffer-string)))
         (should (equal killed (list (car widgets))))
         (should-not (member "about:blank" loaded))
         (should (= (length zerostack--html-rows) 1)))
       (zerostack--handle-event '(:type html_render :request 3 :html "new" :title "Chart"))
       (funcall poll)
       (should (= (length loaded) 3))
       (should (= (length killed) 1))
       (should (= (length widgets) 3))
       (should (plist-get (cdar sent) :result))
       (zerostack--replace-lines 0 lines)
       (should (= (length zerostack--line-markers) 1))
       (should (eq (xwidget-at (- zerostack--notice-start-marker 2)) (car widgets)))
       (should (eq (xwidget-at (- zerostack--notice-start-marker 4)) (caddr widgets)))))))

(ert-deftest zerostack-test-html-preview-timeout-kills-widget ()
  (zerostack-test--with-buffer
   (let (sent widgets poll killed)
     (cl-letf (((symbol-function 'zerostack--html-capable-p) (lambda () t))
               ((symbol-function 'make-xwidget)
                (lambda (&rest _) (push (make-symbol "widget") widgets) (car widgets)))
               ((symbol-function 'xwidget-put) #'ignore)
               ((symbol-function 'xwidget-webkit-goto-uri) #'ignore)
               ((symbol-function 'xwidget-webkit-execute-script)
                (lambda (_ _ callback) (funcall callback "")))
               ((symbol-function 'kill-xwidget) (lambda (w) (push w killed)))
               ((symbol-function 'run-at-time) (lambda (_ _ callback) (setq poll callback) nil)))
       (setq zerostack--send-function (lambda (line) (push (read line) sent)))
       (zerostack--handle-event '(:type html_preview :request 4 :html "<p>slow</p>"))
       (dotimes (_ 49) (funcall poll))
       (should (equal killed (list (car widgets))))
       (should (eq (plist-get (cdar sent) :request) 4))
       (should (equal (plist-get (cdar sent) :error) "WebKit preview timed out"))))))

(ert-deftest zerostack-test-html-render-error-kills-widget ()
  (zerostack-test--with-buffer
   (let (sent widgets poll killed)
     (cl-letf (((symbol-function 'zerostack--html-capable-p) (lambda () t))
               ((symbol-function 'make-xwidget)
                (lambda (&rest _) (push (make-symbol "widget") widgets) (car widgets)))
               ((symbol-function 'xwidget-put) #'ignore)
               ((symbol-function 'xwidget-webkit-goto-uri) #'ignore)
               ((symbol-function 'xwidget-webkit-execute-script)
                (lambda (_ _ callback) (funcall callback "")))
               ((symbol-function 'kill-xwidget) (lambda (w) (push w killed)))
               ((symbol-function 'run-at-time) (lambda (_ _ callback) (setq poll callback) nil)))
       (setq zerostack--send-function (lambda (line) (push (read line) sent)))
       (zerostack--handle-event '(:type html_render :request 5 :html "<p>slow</p>"))
       (dotimes (_ 49) (funcall poll))
       (should (equal killed (list (car widgets))))
       (should-not zerostack--html-rows)
       (should (equal (plist-get (cdar sent) :error) "WebKit preview timed out"))))))

(ert-deftest zerostack-test-sends-all-protocol-commands ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (setq zerostack--cols 100)

     (zerostack-send-hello)
     (zerostack-attach)
     (zerostack-render)
     (zerostack-set-view 120)
     (zerostack-provider-menu "openai-codex")
     (zerostack-model-menu "gpt-5.5")
     (zerostack-subagent-provider-menu "openrouter")
     (zerostack-subagent-models-menu '("deepseek-v4-pro" "gpt-5.5"))
     (zerostack-goal)
     (zerostack-clear-goal)
     (zerostack-list-tools)
     (zerostack-mcp)
     (zerostack-thinking-menu "off")
     (zerostack-send-prompt "hello\nworld")
     (zerostack-compact)
     (zerostack-compact "keep recent tool output")
     (zerostack-loop-start "fix bugs" 2 "cargo test")
     (zerostack-loop-status)
     (zerostack-loop-stop)
     (zerostack-add-file "/tmp/photo.png")
     (zerostack-list-files)
     (cl-letf (((symbol-function 'yes-or-no-p) (lambda (&rest _) t)))
       (zerostack-drop-all-files))
     (zerostack-abort)
     (zerostack-permission-answer 42 'allow-always "bash cargo test")
     (zerostack-request-sessions 7)
     (zerostack-request-status)
     (zerostack-timing)

     (let ((forms (zerostack-test--sent-forms sent)))
       (should (equal (mapcar #'car forms)
                      '(hello attach status render set-view provider model subagent-provider subagent-models goal goal list-tools mcp thinking prompt compact compact loop-start
                              loop-status loop-stop file-add file-list file-drop-all abort
                              permission-answer list-sessions status timing)))
       (should (equal (nth 0 forms) '(hello :request 1 :protocol 1 :cols 100)))
       (should (equal (nth 1 forms) '(attach :request 2 :cols 100 :handoffs t)))
       (should (equal (nth 2 forms) '(status :request 3)))
       (should (equal (nth 3 forms) '(render :request 4 :cols 100)))
       (should (equal (nth 4 forms) '(set-view :request 5 :cols 120)))
       (should (equal (nth 5 forms) '(provider :request 6 :provider "openai-codex")))
       (should (equal (nth 6 forms) '(model :request 7 :model "gpt-5.5")))
       (should (equal (nth 7 forms) '(subagent-provider :request 8 :provider "openrouter")))
       (should (equal (nth 8 forms) '(subagent-models :request 9 :models ("deepseek-v4-pro" "gpt-5.5"))))
       (should (equal (nth 9 forms) '(goal :request 10 :action show)))
       (should (equal (nth 10 forms) '(goal :request 11 :action clear)))
       (should (equal (nth 11 forms) '(list-tools :request 12)))
       (should (equal (nth 12 forms) '(mcp :request 13)))
       (should (equal (nth 13 forms) '(thinking :request 14 :level "off")))
       (should (equal (nth 14 forms) '(prompt :request 15 :text "hello\nworld" :queue t)))
       (should (equal (nth 15 forms) '(compact :request 16)))
       (should (equal (nth 16 forms)
                      '(compact :request 17 :instructions "keep recent tool output")))
       (should (equal (nth 17 forms)
                      '(loop-start :request 18 :prompt "fix bugs" :max 2
                                   :run "cargo test")))
       (should (equal (nth 18 forms) '(loop-status :request 19)))
       (should (equal (nth 19 forms) '(loop-stop :request 20)))
       (should (equal (nth 20 forms) '(file-add :request 21 :path "/tmp/photo.png")))
       (should (equal (nth 21 forms) '(file-list :request 22)))
       (should (equal (nth 22 forms) '(file-drop-all :request 23)))
       (should (equal (nth 23 forms) '(abort :request 24)))
       (should (equal (nth 24 forms)
                      '(permission-answer :request 42 :decision allow-always
                                          :pattern "bash cargo test")))
       (should (equal (nth 25 forms) '(list-sessions :request 25 :limit 7)))
       (should (equal (nth 26 forms) '(status :request 26)))
       (should (equal (nth 27 forms) '(timing :request 27)))))))

(ert-deftest zerostack-test-subagents-menu-sends-session-command ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack-subagents-menu "off")
     (should (equal (car (zerostack-test--sent-forms sent))
                    '(subagents :request 1 :state "off"))))))

(ert-deftest zerostack-test-timing-response-opens-separate-buffer ()
  (zerostack-test--with-buffer
   (let ((chat-buffer (current-buffer))
         (zerostack--session "session-1")
         shown)
     (cl-letf (((symbol-function 'display-buffer)
                (lambda (buffer &rest _)
                  (setq shown buffer))))
       (zerostack--handle-form
        '(timing :request 1 :message "session timing\n  commands: 1.2s total")))
     (should (buffer-live-p shown))
     (should (equal (buffer-name shown) "*zerostack timing: session-1*"))
     (should (eq (buffer-local-value 'major-mode shown) 'special-mode))
     (should (string-match-p "commands: 1.2s total"
                             (with-current-buffer shown (buffer-string))))
     (should-not (string-match-p "commands: 1.2s total"
                                 (with-current-buffer chat-buffer (buffer-string))))
     (kill-buffer shown))))

(ert-deftest zerostack-test-send-form-escapes-newlines ()
  (zerostack-test--with-buffer
   (let ((line (zerostack--send-form '(prompt :request 1 :text "hello\nworld"))))
     (should (equal (length (split-string line "\n")) 2))
     (should (equal (zerostack-test--decode-line line)
                    '(prompt :request 1 :text "hello\nworld"))))))

(ert-deftest zerostack-test-compact-marks-buffer-busy-until-complete ()
  (zerostack-test--with-buffer
   (let (sent notified)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (cl-letf (((symbol-function 'zerostack--notify-ready)
                (lambda () (setq notified t))))
       (zerostack-compact)
       (should zerostack--thinking)
       (should (equal zerostack--status "compacting..."))
       (should (equal (car (zerostack-test--sent-forms sent))
                      '(compact :request 1)))
       (zerostack--handle-ok '(:request 1 :compacted t :messages 2 :saved-tokens 10 :message "compressed"))
       (should-not zerostack--thinking)
       (should-not zerostack--status)
       (should-not notified)
       (sit-for 0.25)
       (should notified)))))

(ert-deftest zerostack-test-compact-error-clears-busy-state ()
  (zerostack-test--with-buffer
   (zerostack--set-thinking t)
   (zerostack--set-status "compacting...")
   (zerostack--handle-form '(error :request 1 :message "cannot compact while an agent turn is running"))
   (should-not zerostack--thinking)
   (should-not zerostack--status)
   (should (string-match-p "cannot compact" (buffer-string)))))

(ert-deftest zerostack-test-compact-ok-requests-render-refresh ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack--handle-ok '(:request 1 :compacted t :messages 2 :saved-tokens 10 :message "compressed"))
     (should (equal (car (zerostack-test--sent-forms sent))
                    '(render :request 1 :cols 100))))))

(ert-deftest zerostack-test-compact-done-requests-render-refresh ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack--handle-event '(:type compact-done :compacted t))
     (should (equal (car (zerostack-test--sent-forms sent))
                    '(render :request 1 :cols 100))))))

(ert-deftest zerostack-test-goal-nudge-cancels-ready-notification ()
  (zerostack-test--with-buffer
   (let (notified)
     (cl-letf (((symbol-function 'zerostack--notify-ready)
                (lambda () (setq notified t))))
       (zerostack--set-thinking t)
       (zerostack--handle-form
        '(event :seq 1 :session "s" :type done :turn 1))
       (should-not zerostack--thinking)
       (zerostack--handle-form
        '(event :seq 2 :session "s" :type goal-nudge :message "goal still open; continuing..."))
       (should zerostack--thinking)
       (sit-for 0.25)
       (should-not notified)))))

(ert-deftest zerostack-test-compact-finished-clears-busy-state ()
  (zerostack-test--with-buffer
   (zerostack--handle-event '(:type compact-started))
   (should zerostack--thinking)
   (should (equal zerostack--status "compacting..."))
   (zerostack--handle-event '(:type compact-finished))
   (should-not zerostack--thinking)
   (should-not zerostack--status)))

(ert-deftest zerostack-test-mid-turn-compact-done-keeps-buffer-active ()
  (zerostack-test--with-buffer
   (zerostack--handle-event '(:type compact-started :mid-turn t))
   (zerostack--handle-event '(:type compact-done :mid-turn t :compacted t))
   (should zerostack--thinking)
   (should (equal zerostack--status "continuing..."))))

(ert-deftest zerostack-test-mid-turn-compact-noop-clears-busy-state ()
  (zerostack-test--with-buffer
   (zerostack--handle-event '(:type compact-started :mid-turn t))
   (zerostack--handle-event '(:type compact-done :mid-turn t :compacted nil))
   (should-not zerostack--thinking)
   (should-not zerostack--status)))

(ert-deftest zerostack-test-auto-compact-updates-tokens-and-keeps-buffer-active ()
  (zerostack-test--with-buffer
   (setq zerostack--tokens 900
         zerostack--context-window 1000)
   (zerostack--handle-event
    '(:type compact-done :auto t :compacted t :tokens 250 :context-window 1000))
   (should (= zerostack--tokens 250))
   (should (= zerostack--context-window 1000))
   (should zerostack--thinking)
   (should (equal zerostack--status "continuing..."))))

(ert-deftest zerostack-test-stream-output-restores-thinking-after-stale-idle ()
  (zerostack-test--with-buffer
   (zerostack--set-thinking nil)
   (zerostack--set-status nil)
   (zerostack--handle-event
    '(:type assistant-render :replace-from 0
            :lines ((:text "still running" :face zs-normal))))
   (should zerostack--thinking)
   (should (equal zerostack--status "thinking..."))))

(ert-deftest zerostack-test-stream-render-flushes-pending-history-backfill ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines 0 '((:text "recent" :face zs-normal)))
   (zerostack--queue-prepend-lines '((:text "older" :face zs-normal)))
   (zerostack--handle-event
    '(:type assistant-render :replace-from 2
            :lines ((:text "< Implemented" :face zs-normal))))
   (zerostack--handle-event
    '(:type assistant-render :replace-from 2
            :lines ((:text "< Implemented the fix" :face zs-normal))))
   (should-not zerostack--backfill-queue)
   (should-not zerostack--backfill-timer)
   (should
    (equal
     (mapcar
      (lambda (marker)
        (save-excursion
          (goto-char marker)
          (buffer-substring-no-properties marker (line-end-position))))
      zerostack--line-markers)
     '("older" "recent" "< Implemented the fix")))))

(ert-deftest zerostack-test-completion-call-restores-thinking-after-stale-idle ()
  (zerostack-test--with-buffer
   (zerostack--set-thinking nil)
   (zerostack--handle-event '(:type completion-call :provider "openai" :model "gpt"))
   (should zerostack--thinking)))

(ert-deftest zerostack-test-command-menu-fallback-dispatches-to-protocol ()
  (zerostack-test--with-buffer
   (let (dispatched)
     (let ((choices '("attach" "compact" "loop" "thinking" "timing" "provider" "model" "subagent-provider" "subagent-model" "goal" "clear-goal" "hydrate" "tools" "mcp" "view" "restart")))
       (cl-letf (((symbol-function 'completing-read)
                  (lambda (&rest _) (pop choices)))
                 ((symbol-function 'zerostack-attachment-menu)
                  (lambda () (interactive) (push 'attach dispatched)))
                 ((symbol-function 'zerostack-compact)
                  (lambda () (interactive) (push 'compact dispatched)))
                 ((symbol-function 'zerostack-loop)
                  (lambda () (interactive) (push 'loop dispatched)))
                 ((symbol-function 'zerostack-thinking-menu)
                  (lambda (&optional _) (interactive) (push 'thinking dispatched)))
                 ((symbol-function 'zerostack-timing)
                  (lambda () (interactive) (push 'timing dispatched)))
                 ((symbol-function 'zerostack-provider-menu)
                  (lambda (&optional _) (interactive) (push 'provider dispatched)))
                 ((symbol-function 'zerostack-model-menu)
                  (lambda (&optional _) (interactive) (push 'model dispatched)))
                 ((symbol-function 'zerostack-subagent-provider-menu)
                  (lambda (&optional _) (interactive) (push 'subagent-provider dispatched)))
                 ((symbol-function 'zerostack-subagent-models-menu)
                  (lambda (&optional _) (interactive) (push 'subagent-model dispatched)))
                  ((symbol-function 'zerostack-goal)
                   (lambda (&optional _) (interactive) (push 'goal dispatched)))
                  ((symbol-function 'zerostack-clear-goal)
                   (lambda () (interactive) (push 'clear-goal dispatched)))
                  ((symbol-function 'zerostack-rerun-hydrate)
                   (lambda () (interactive) (push 'hydrate dispatched)))
                  ((symbol-function 'zerostack-list-tools)
                   (lambda () (interactive) (push 'tools dispatched)))
                  ((symbol-function 'zerostack-mcp)
                   (lambda () (interactive) (push 'mcp dispatched)))
                 ((symbol-function 'zerostack-set-view)
                  (lambda () (interactive) (push 'view dispatched)))
                 ((symbol-function 'zerostack-restart-daemon)
                  (lambda () (interactive) (push 'restart dispatched))))
         (dotimes (_ 16)
           (zerostack--command-menu-fallback))))
     (should (equal (nreverse dispatched) '(attach compact loop thinking timing provider model subagent-provider subagent-model goal clear-goal hydrate tools mcp view restart))))))

(ert-deftest zerostack-test-restart-daemon-reuses_session_without_closing_buffer ()
  (zerostack-test--with-buffer
   (let (deleted started)
     (setq zerostack--session "session-1"
           zerostack--server-args '("--reasoning-effort" "medium")
           zerostack--socket "/tmp/old.sock"
           zerostack--line-buffer "partial")
     (cl-letf (((symbol-function 'zerostack--delete-current-processes)
                (lambda () (setq deleted t)))
               ((symbol-function 'zerostack--start-server)
                (lambda (args) (setq started args))))
       (zerostack-restart-daemon)
       (should deleted)
       (should (equal started '("--session" "session-1")))
       (should-not zerostack--socket)
       (should (string-empty-p zerostack--line-buffer))
       (should (string-match-p "restarting zerostack --emacs" (buffer-string)))))))

(ert-deftest zerostack-test-restart-idle-sessions-skips-busy-and-starting-sessions ()
  (let ((idle (generate-new-buffer " *zerostack-idle*"))
        (thinking (generate-new-buffer " *zerostack-thinking*"))
        (starting (generate-new-buffer " *zerostack-starting*"))
        (permission (generate-new-buffer " *zerostack-permission*"))
        (unowned (generate-new-buffer " *zerostack-unowned*"))
        restarted)
    (unwind-protect
        (progn
          (dolist (buffer (list idle thinking starting permission unowned))
            (with-current-buffer buffer
              (zerostack-mode)
              (setq zerostack--server-process 'owned)))
          (with-current-buffer thinking
            (setq zerostack--thinking t))
          (with-current-buffer starting
            (setq zerostack--startup-timer t))
          (with-current-buffer permission
            (puthash 1 '(:tool "bash") zerostack--pending-permissions))
          (with-current-buffer unowned
            (setq zerostack--server-process nil))
          (cl-letf (((symbol-function 'zerostack-board--fetch)
                     (lambda ()
                       '(zerostack-board :loose-workspaces
                         ((:sessions ((:id "idle" :alive t :activity "idle")
                                      (:id "thinking" :alive t :activity "running")
                                      (:id "starting" :alive t :activity "idle")
                                      (:id "permission" :alive t :activity "waiting-permission")))))))
                    ((symbol-function 'zerostack--find-chat-buffer)
                     (lambda (id &rest _)
                       (cdr (assoc id `(("idle" . ,idle) ("thinking" . ,thinking)
                                        ("starting" . ,starting) ("permission" . ,permission))))))
                    ((symbol-function 'zerostack--chat-buffer-p)
                     (lambda (buffer)
                       (memq buffer (list idle thinking starting permission unowned))))
                    ((symbol-function 'process-live-p)
                     (lambda (process) (eq process 'owned)))
                    ((symbol-function 'zerostack-restart-daemon)
                     (lambda () (push (current-buffer) restarted))))
            (zerostack-restart-idle-sessions))
          (should (equal restarted (list idle))))
      (dolist (buffer (list idle thinking starting permission unowned))
        (when (buffer-live-p buffer)
          (kill-buffer buffer))))))

(ert-deftest zerostack-test-command-menu-permission-selection ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (puthash 9 '(:request 9 :tool "bash") zerostack--pending-permissions)
     (let ((choices '("9  bash" "allow-always")))
       (cl-letf (((symbol-function 'completing-read)
                  (lambda (&rest _) (pop choices)))
                 ((symbol-function 'read-string)
                  (lambda (&rest _) "bash .*cargo")))
         (zerostack-permission-menu)))
     (should (equal (car (zerostack-test--sent-forms sent))
                    '(permission-answer :request 9 :decision allow-always
                                        :pattern "bash .*cargo"))))))

(ert-deftest zerostack-test-command-menu-skill-selection-inserts-directive ()
  (zerostack-test--with-buffer
   (cl-letf (((symbol-function 'zerostack--discover-skills)
              (lambda ()
                '((:name "render-review"
			 :description "Review rendered output"
			 :path "/repo/.claude/skills/render-review/SKILL.md"))))
             ((symbol-function 'completing-read)
              (lambda (&rest _) "render-review — Review rendered output")))
     (zerostack-skill-menu)
     (should (string-match-p
              "Use the render-review skill at /repo/.claude/skills/render-review/SKILL.md\."
              (buffer-substring-no-properties
               (marker-position zerostack--input-marker)
               (point-max)))))))

(ert-deftest zerostack-test-clipboard_path_is_not_attached ()
  (zerostack-test--with-buffer
   (let (sent yanked)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (cl-letf (((symbol-function 'gui-get-selection)
                (lambda (_selection target)
                  (when (memq target '(UTF8_STRING STRING TEXT))
                    "/tmp/image.png")))
               ((symbol-function 'zerostack--clipboard-command-output)
                (lambda (&rest _) nil))
               ((symbol-function 'yank)
                (lambda (&rest _)
                  (interactive)
                  (setq yanked t))))
       (zerostack-yank))
     (should yanked)
     (should-not sent))))

(ert-deftest zerostack-test-clipboard_image_is_written_to_temp_file ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (cl-letf (((symbol-function 'gui-get-selection)
                (lambda (_selection target)
                  (when (eq target 'image/png) "PNGDATA"))))
       (zerostack-add-clipboard))
     (let* ((form (car (zerostack-test--sent-forms sent)))
            (path (plist-get (cdr form) :path)))
       (should (equal (car form) 'file-add))
       (should (string-suffix-p ".png" path))
       (should (file-exists-p path))
       (should (member path zerostack--clipboard-temp-files))
       (zerostack--cleanup-clipboard-temp-files)
       (should-not (file-exists-p path))))))

(ert-deftest zerostack-test-yank_media_image_is_attached ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack--yank-media-image 'image/png "PNGDATA")
     (let* ((form (car (zerostack-test--sent-forms sent)))
            (path (plist-get (cdr form) :path)))
       (should (equal (car form) 'file-add))
       (should (string-suffix-p ".png" path))
       (should (file-exists-p path))
       (should (member path zerostack--clipboard-temp-files))
       (zerostack--cleanup-clipboard-temp-files)
       (should-not (file-exists-p path))))))

(ert-deftest zerostack-test-yank-attaches-image-before-regular-yank ()
  (zerostack-test--with-buffer
   (let (sent yanked)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (cl-letf (((symbol-function 'gui-get-selection)
                (lambda (_selection target)
                  (when (eq target 'image/png) "PNGDATA")))
               ((symbol-function 'zerostack--clipboard-command-output)
                (lambda (&rest _) nil))
               ((symbol-function 'yank)
                (lambda (&rest _)
                  (setq yanked t))))
       (zerostack-yank))
     (let* ((form (car (zerostack-test--sent-forms sent)))
            (path (plist-get (cdr form) :path)))
       (should-not yanked)
       (should (equal (car form) 'file-add))
       (should (string-suffix-p ".png" path))
       (zerostack--cleanup-clipboard-temp-files)))))

(ert-deftest zerostack-test-yank-falls-back-to-regular-yank ()
  (zerostack-test--with-buffer
   (let (yanked)
     (cl-letf (((symbol-function 'zerostack-add-clipboard)
                (lambda (&optional quiet)
                  (should quiet)
                  nil))
               ((symbol-function 'yank)
                (lambda (&rest _)
                  (interactive)
                  (setq yanked t))))
       (zerostack-yank))
     (should yanked)
     (should (eq (lookup-key zerostack-mode-map [remap yank])
                 'zerostack-yank)))))

(ert-deftest zerostack-test-skill-menu-falls-back-to-board-metadata ()
  (let* ((root (make-temp-file "zerostack-skills" t))
         (stale (expand-file-name "stale" root))
         (worktree (expand-file-name "demo-worktree" root))
         (skill-file (expand-file-name ".claude/skills/render-review/SKILL.md" worktree))
         (snapshot `(zerostack-board
                     :version 1
                     :projects
                     ((:name "demo"
			     :path ,worktree
			     :worktrees
			     ((:path ,worktree
				     :sessions
				     ((:id "session-1"
					   :title "Demo session"
					   :cwd ,worktree
					   :socket "/tmp/demo.sock")))))))))
    (unwind-protect
        (progn
          (make-directory (file-name-directory skill-file) t)
          (with-temp-file skill-file
            (insert "---\n"
                    "name: render-review\n"
                    "description: Review demo rendering.\n"
                    "---\n"
                    "Use for the native Emacs demo.\n"))
          (make-directory stale t)
          (zerostack-test--with-buffer
           (let ((zerostack--home-skill-dirs nil)
                 (zerostack--worktree-dir stale)
                 (zerostack--cwd stale)
                 (zerostack--session "session-1")
                 (zerostack--socket "/tmp/demo.sock"))
             (cl-letf (((symbol-function 'zerostack-board--fetch)
                        (lambda () snapshot))
                       ((symbol-function 'completing-read)
                        (lambda (&rest _) "render-review — Review demo rendering.")))
               (zerostack-skill-menu))
             (should (equal zerostack--worktree-dir
                            (file-name-as-directory worktree)))
             (should (string-match-p
                      (regexp-quote
                       (format "Use the render-review skill at %s. " skill-file))
                      (buffer-substring-no-properties
                       (marker-position zerostack--input-marker)
                       (point-max)))))))
      (delete-directory root t))))

(ert-deftest zerostack-test-input-line-is-erc-style ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (goto-char (point-max))
     (insert "normal prompt")
     (zerostack-send-input)
     (should (equal (car (zerostack-test--sent-forms sent))
                    '(prompt :request 1 :text "normal prompt" :queue t)))
     (should (string-empty-p
              (buffer-substring-no-properties
               (marker-position zerostack--input-marker)
               (point-max))))

     (goto-char (point-max))
     (insert "/compact now")
     (zerostack-send-input)
     (let ((forms (zerostack-test--sent-forms sent)))
       (should (equal (cadr forms)
                      '(prompt :request 2 :text "/compact now" :queue t)))))))

(ert-deftest zerostack-test-reasoning-efforts-use-server-metadata ()
  (zerostack-test--with-buffer
   (zerostack--update-provider-model
    '(:reasoning-effort-supported t
      :reasoning-effort "xhigh"
      :reasoning-efforts ("none" "low" "medium" "high" "xhigh" "max")))
   (should (equal zerostack--reasoning-effort "xhigh"))
   (should (equal zerostack--reasoning-efforts
                  '("none" "low" "medium" "high" "xhigh" "max")))
   (let (seen)
     (cl-letf (((symbol-function 'completing-read)
                (lambda (_prompt collection &rest _)
                  (setq seen collection)
                  "max"))
               ((symbol-function 'zerostack--send-command) (lambda (&rest _))))
       (zerostack-thinking-menu))
     (should (equal seen
                    '("on" "off" "none" "low" "medium" "high" "xhigh" "max"))))))

(ert-deftest zerostack-test-reasoning-efforts-fall-back-for-old-server ()
  (zerostack-test--with-buffer
   (setq zerostack--reasoning-effort-supported t)
   (should (equal (zerostack--reasoning-effort-options)
                  '("minimal" "low" "medium" "high")))))

(ert-deftest zerostack-test-input-line-shows-thinking-level ()
  (zerostack-test--with-buffer
   (setq zerostack--model "gpt-test")
   (zerostack--handle-ok '(:request 1 :thinking "off" :reasoning-tokens 12000))
   (should (string-match-p "thinking:off | thinking:12k | gpt-test" (buffer-string)))))

(ert-deftest zerostack-test-control-return-inserts-newline ()
  (zerostack-test--with-buffer
   (goto-char (point-max))
   (insert "hello")
   (zerostack-insert-newline)
   (insert "world")
   (should (equal (buffer-substring-no-properties
                   (marker-position zerostack--input-marker)
                   (marker-position zerostack--controls-start-marker))
                  "hello\nworld"))))

(ert-deftest zerostack-test-only-user-input-records-undo ()
  (zerostack-test--with-buffer
   (setq buffer-undo-list nil)
   (zerostack--replace-lines 0 '((:text "server" :face zs-normal)))
   (zerostack--set-status "thinking")
   (zerostack--set-notice "notice")
   (puthash 1 '(:request 1 :tool "bash" :input "echo hi") zerostack--pending-permissions)
   (zerostack--refresh-permission-buttons)
   (clrhash zerostack--pending-permissions)
   (zerostack--refresh-permission-buttons)
   (zerostack--insert-input "generated")
   (zerostack--clear-input)
   (should (null buffer-undo-list))
   (goto-char (marker-position zerostack--controls-start-marker))
   (insert "typed")
   (should buffer-undo-list)
   (let ((inhibit-read-only t))
     (primitive-undo 1 buffer-undo-list))
   (should (string-empty-p
            (buffer-substring-no-properties
             (marker-position zerostack--input-marker)
             (marker-position zerostack--controls-start-marker))))))

(ert-deftest zerostack-test-buffered-protocol-input ()
  (zerostack-test--with-buffer
   (zerostack--consume-chunk "(ready :protocol 1 :session \"abc\"")
   (should (equal zerostack--line-buffer "(ready :protocol 1 :session \"abc\""))
   (zerostack--consume-chunk " :pid 1 :socket \"/tmp/sock\")\n(event :seq 1 :session \"abc\" :type session-render ")
   (should (equal zerostack--session "abc"))
   (zerostack--consume-chunk ":replace-from 0 :lines ((:text \"hello\" :face zs-normal)))\n")
   (should (string-empty-p zerostack--line-buffer))
   (should (string-match-p "hello" (buffer-string)))
   (should (= 1 (length zerostack--line-markers)))))

(ert-deftest zerostack-test-handles-every-server-form-and-event ()
  (zerostack-test--with-buffer
   (zerostack--handle-form
    '(ready :protocol 1 :session "s" :pid 123 :socket "/tmp/sock"))
   (should (equal zerostack--session "s"))
   (zerostack--handle-form
    '(ok :request 1 :protocol 1 :session "s" :pid 123 :cols 111 :socket "/tmp/sock"
         :provider "openai-codex" :model "gpt-5.5" :tokens 20 :context-window 100))
   (should (= zerostack--cols 111))
   (should (equal zerostack--provider "openai-codex"))
   (should (equal zerostack--model "gpt-5.5"))
   (should (equal zerostack--tokens 20))
   (should (equal zerostack--context-window 100))
   (should (string-match-p "gpt-5.5 | (20/20%)" (buffer-string)))
   (zerostack--handle-form '(error :request 2 :message "bad request"))
   (should (string-match-p "bad request" zerostack--last-notice))
   (zerostack--handle-form
    '(sessions :request 3
               :items ((:session "s1" :pid 1 :cwd "/repo" :model "m"
				 :provider "p" :created-at "c" :updated-at "u"
				 :title "t" :tokens 30 :context-window 100 :protocol 1 :socket "/tmp/s1"))))
   (should (string-match-p "sessions" (buffer-string)))
   (zerostack--handle-form
    '(status :request 4
             :session (:session "s" :pid 123 :cwd "/repo" :model "m"
				:provider "p" :created-at "c" :updated-at "u"
				:title "t" :protocol 1 :socket "/tmp/sock")))
   (should (equal zerostack--provider "p"))
   (should (equal zerostack--model "m"))
   (zerostack--handle-form
    '(event :seq 0 :session "s" :type loop-started :turn 1
            :active t :iteration 1 :label "LOOP 1/2" :max 2
            :plan "LOOP_PLAN.md" :prompt "fix bugs"))
   (should zerostack--loop-active)
   (should zerostack--thinking)
   (should (equal zerostack--loop-label "LOOP 1/2"))
   (should (string-match-p "loop LOOP 1/2" (buffer-string)))

   (zerostack--handle-form
    '(event :seq 1 :session "s" :type session-render :replace-from 0
            :lines ((:text "session" :face zs-heading))))
   (should (= 1 (length zerostack--line-markers)))
   (zerostack--handle-form
    '(event :seq 2 :session "s" :type user-render :turn 1 :replace-from 1
            :lines ((:text "> hi" :face zs-user))))
   (zerostack--handle-form
    `(event :seq 3 :session "s" :type assistant-render :turn 1 :replace-from 2
            :lines ((:text "< math $x$" :face zs-normal
			   :latex (,zerostack-test--latex-item)))))
   (should (gethash "turn-1-latex-1" zerostack--latex-items))
   (zerostack--handle-form
    `(event :seq 4 :session "s" :type reasoning-render :turn 1 :replace-from 3
            :lines ((:text "thinking: 17 B" :face zs-reasoning
			   :artifact ,zerostack-test--tool-artifact))))
   (save-excursion
     (goto-char (point-min))
     (search-forward "thinking: 17 B")
     (backward-char 1)
     (should (equal (plist-get (get-text-property (point) 'zerostack-artifact) :path)
                    "/tmp/zerostack-tool.txt"))
     (let ((face (get-text-property (point) 'face)))
       (should (memq 'zerostack-link-face (if (listp face) face (list face))))
       (should (memq 'zerostack-reasoning-face (if (listp face) face (list face))))))
   (zerostack--handle-form
    '(event :seq 5 :session "s" :type tool-call :turn 1
            :name "bash" :summary "bash cargo test" :args "{}"))
   (zerostack--handle-form
    '(event :seq 6 :session "s" :type subagent-tool-call :turn 1
            :name "task" :summary "task explore" :args "{}"))
   (zerostack--handle-form
    `(event :seq 7 :session "s" :type tool-result :turn 1 :name "bash"
            :chars 17 :preview "ok" :artifact ,zerostack-test--tool-artifact))
   (should (cl-find "/tmp/zerostack-tool.txt" zerostack--artifacts
                    :key (lambda (artifact) (plist-get artifact :path))
                    :test #'equal))
   (zerostack--handle-form
    '(event :seq 8 :session "s" :type completion-call :turn 1
            :call-index 0 :input-tokens 10 :output-tokens 2))
   (zerostack--handle-form
    '(event :seq 9 :session "s" :type permission-request :request 8
            :tool "bash" :input "cargo test" :suggested-pattern "cargo test"))
   (should (gethash 8 zerostack--pending-permissions))
   (zerostack--handle-form
    '(event :seq 10 :session "s" :type permission-answered :request 8
            :decision allow-once))
   (zerostack--handle-form
    '(event :seq 11 :session "s" :type reasoning :turn 1 :preview "thinking"
            :artifact nil))
   (zerostack--handle-form
    '(event :seq 12 :session "s" :type done :turn 1
            :input-tokens 10 :output-tokens 2))
   (should zerostack--loop-active)
   (setq zerostack--loop-active nil)
   (zerostack--handle-form
    '(event :seq 12 :session "s" :type done :turn 1
            :input-tokens 10 :output-tokens 2))
   (should-not zerostack--thinking)
   (zerostack--handle-form
    '(event :seq 12 :session "s" :type goal-nudge :message "goal still open; continuing..."))
   (should zerostack--thinking)
   (should (equal zerostack--status "continuing goal"))
   (zerostack--handle-form
    `(event :seq 13 :session "s" :type latex-preview-ready :turn 1
            :items (,zerostack-test--latex-item)))
   (should (cl-some (lambda (overlay) (overlay-get overlay 'zerostack-latex))
                    (overlays-in (point-min) (point-max))))
   (zerostack--handle-form
    '(event :seq 14 :session "s" :type loop-stopped :reason max))
   (should-not zerostack--loop-active)
   (zerostack--handle-form '(event :seq 15 :session "s" :type aborted))
   (zerostack--handle-form
    '(event :seq 16 :session "s" :type error :turn 1 :message "failed"))
   (should (string-match-p "failed" zerostack--last-notice))))

(ert-deftest zerostack-test-render-replace-from-deletes-tail-only ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0
    '((:text "a" :face zs-normal)
      (:text "b" :face zs-normal)
      (:text "c" :face zs-normal)))
   (should (= 3 (length zerostack--line-markers)))
   (zerostack--replace-lines
    1
    '((:text "B" :face zs-heading)))
   (should (= 2 (length zerostack--line-markers)))
   (let ((text (buffer-string)))
     (should (string-match-p "a" text))
     (should (string-match-p "B" text))
     (should-not (string-match-p "c" text)))))

(ert-deftest zerostack-test-local-notices-do-not-affect-render-indexes ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0
    '((:text "transcript a" :face zs-normal)))
   (zerostack--append-local-line "thinking locally" 'zs-reasoning)
   (should (= 1 (length zerostack--line-markers)))
   (zerostack--replace-lines
    1
    '((:text "transcript b" :face zs-normal)))
   (should (= 2 (length zerostack--line-markers)))
   (let* ((text (buffer-string))
          (a (string-match "transcript a" text))
          (b (string-match "transcript b" text))
          (notice (string-match "thinking locally" text)))
     (should a)
     (should b)
     (should notice)
     (should (< a b))
     (should (< b notice)))))

(ert-deftest zerostack-test-wire-line-applies-span-faces ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0
    '((:text "Title bold code table"
	     :face zs-normal
	     :spans ((:text "Title" :face zs-heading)
		     (:text " bold" :face zs-bold)
		     (:text " code" :face zs-code)
		     (:text " table" :face zs-table)))))
   (let ((title (text-property-any (point-min) (point-max) 'face 'zerostack-heading-face))
         (bold (text-property-any (point-min) (point-max) 'face 'zerostack-bold-face))
         (code (text-property-any (point-min) (point-max) 'face 'zerostack-code-face))
         (table (text-property-any (point-min) (point-max) 'face 'zerostack-table-face)))
     (should title)
     (should bold)
     (should code)
     (should table))))

(ert-deftest zerostack-test-routine-events-do-not-insert-local-lines ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0
    '((:text "server transcript" :face zs-normal)))
   (zerostack--handle-form
    '(ready :protocol 1 :session "s" :pid 123 :socket "/tmp/sock"))
   (zerostack--handle-form
    `(event :seq 1 :session "s" :type tool-result :turn 1 :name "bash"
            :chars 17 :preview "ok" :artifact ,zerostack-test--tool-artifact))
   (zerostack--handle-form
    '(event :seq 2 :session "s" :type done :turn 1
            :input-tokens 10 :output-tokens 2))
   (let ((text (buffer-string)))
     (should (string-match-p "server transcript" text))
     (should-not (string-match-p "ready:" text))
     (should-not (string-match-p "tool output:" text))
     (should-not (string-match-p "done:" text)))
   (zerostack--handle-form
    '(event :seq 3 :session "s" :type tool-render :turn 1 :replace-from 1
            :lines ((:text "tool rendered by server" :face zs-tool))))
   (should (string-match-p "tool rendered by server" (buffer-string)))))

(ert-deftest zerostack-test-activity-row-update-is-local-and-preserves-input ()
  (zerostack-test--with-buffer
   (let ((artifact '(:kind activity-log :path "/tmp/activity")))
     (zerostack--replace-lines
      0 `((:text "before" :face zs-normal)
          (:text "◈ 1 calls · 1 running  [activity]" :face zs-muted
           :message-index 7 :role tool-call :artifact ,artifact)
          (:text "after" :face zs-normal)))
     (goto-char (point-max))
     (insert "draft")
     (let ((offset (- (point) zerostack--input-marker))
           (after (nth 2 zerostack--line-markers)))
       (cl-letf (((symbol-function 'zerostack--replace-lines)
                  (lambda (&rest _) (ert-fail "must not rebuild transcript")))
                 ((symbol-function 'zerostack--remember-artifact)
                  (lambda (&rest _) (ert-fail "must not scan artifact cache"))))
         (dotimes (i 100)
           (zerostack--handle-event
            `(:type activity-row :message-index 7
              :lines ((:text ,(format "◈ %s calls · complete  [activity]" (+ i 2))
                       :face zs-muted :message-index 7 :role tool-call :artifact ,artifact)))))
         (zerostack--handle-event '(:type activity-row :message-index 999)))
       (should (= (length zerostack--line-markers) 3))
       (should (= (- (point) zerostack--input-marker) offset))
       (should (equal (buffer-substring-no-properties after (+ after 5)) "after"))
       (should (string-match-p "before\n◈ 101 calls · complete  \\[activity\\]\nafter" (buffer-string)))
       (should (equal (buffer-substring-no-properties zerostack--input-marker (point-max)) "draft"))
       (goto-char (nth 1 zerostack--line-markers))
       (should (eq (get-text-property (point) 'face) 'zerostack-muted-face))
       (search-forward "[activity]")
       (should (equal (get-text-property (1- (point)) 'zerostack-artifact) artifact))))))

(ert-deftest zerostack-test-activity-updates-survive-prefix-insertion ()
  (dolist (operation '(prepend replace))
    (zerostack-test--with-buffer
     (let ((artifact '(:kind activity-log :path "/tmp/activity")))
       (zerostack--replace-lines
        0 `((:text "old activity  [activity]" :face zs-muted
             :message-index 7 :role tool-call :artifact ,artifact)
            (:text "after" :face zs-normal)))
       (if (eq operation 'prepend)
           (zerostack--prepend-lines '((:text "older" :face zs-normal)))
         (zerostack--replace-lines 0 '((:text "older" :face zs-normal)) 0))
       (zerostack--handle-event
        `(:type activity-row :message-index 7
          :lines ((:text "new activity  [activity]" :face zs-muted
                   :message-index 7 :role tool-call :artifact ,artifact))))
       (should (string-match-p "older\nnew activity  \\[activity\\]\nafter" (buffer-string)))
       (should (= (length zerostack--line-markers) 3))))))

(ert-deftest zerostack-test-activity-update-waits-for-backfill-without-flushing-it ()
  (zerostack-test--with-buffer
   (let ((artifact '(:kind activity-log :path "/tmp/activity")))
     (zerostack--replace-lines 0 '((:text "tail" :face zs-normal)))
     (cl-letf (((symbol-function 'zerostack--flush-backfill)
                (lambda () (ert-fail "must not force history rendering"))))
       (zerostack--handle-event
        `(:type activity-row :message-index 7
          :lines ((:text "latest activity  [activity]" :face zs-muted
                   :message-index 7 :role tool-call :artifact ,artifact)))))
     (zerostack--prepend-lines
      `((:text "stale activity  [activity]" :face zs-muted
         :message-index 7 :role tool-call :artifact ,artifact)))
     (should (string-match-p "latest activity" (buffer-string)))
     (should-not (string-match-p "stale activity" (buffer-string)))
     (should-not (gethash 7 zerostack--pending-activity-rows)))))

(ert-deftest zerostack-test-parallel-tool-row-update-preserves-neighbors-and-input ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0 '((:text "bash first" :face zs-tool :message-index 1 :role tool-call)
        (:text "bash second" :face zs-tool :message-index 2 :role tool-call)
        (:text "thinking" :face zs-reasoning)))
   (goto-char (point-max))
   (insert "draft")
   (let ((offset (- (point) (marker-position zerostack--input-marker))))
     (zerostack--handle-form
      `(event :seq 1 :session "s" :type tool-row :message-index 1
              :lines ((:text "bash(live output) first" :face zs-tool
                       :message-index 1 :role tool-call
                       :artifact ,zerostack-test--tool-artifact))))
     (should (= (length zerostack--line-markers) 3))
     (should (= (- (point) (marker-position zerostack--input-marker)) offset))
     (should (string-match-p "bash(live output) first\nbash second\nthinking" (buffer-string)))
     (should (equal (buffer-substring-no-properties zerostack--input-marker (point-max)) "draft"))
     (save-excursion
       (goto-char (car zerostack--line-markers))
       (should (equal (get-text-property (point) 'zerostack-artifact)
                      zerostack-test--tool-artifact)))
     (zerostack--handle-form
      '(event :seq 2 :session "s" :type tool-row :message-index 2
              :lines ((:text "bash(output) second" :face zs-tool :message-index 2 :role tool-call))))
     (should (string-match-p "bash(live output) first\nbash(output) second\nthinking" (buffer-string)))
     (should (= (length zerostack--line-markers) 3)))))

(ert-deftest zerostack-test-render-updates-preserve-current-input ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0
    '((:text "latest message" :face zs-normal)))
   (goto-char (point-max))
   (insert "draft input")
   (zerostack--replace-lines
    1
    '((:text "stream update" :face zs-normal)))
   (should (equal (buffer-substring-no-properties
                   (marker-position zerostack--input-marker)
                   (point-max))
                  "draft input"))
   (let ((text (buffer-string)))
     (should (string-match-p "latest message" text))
     (should (string-match-p "stream update" text)))))

(ert-deftest zerostack-test-render-updates-preserve-input-point ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0
    '((:text "latest message" :face zs-normal)))
   (goto-char (point-max))
   (insert "draft input")
   (goto-char (+ (marker-position zerostack--input-marker) 5))
   (zerostack--replace-lines
    1
    '((:text "stream update" :face zs-normal)))
   (should (= (point) (+ (marker-position zerostack--input-marker) 5)))
   (should (equal (buffer-substring-no-properties
                   (marker-position zerostack--input-marker)
                   (point-max))
                  "draft input"))))

(ert-deftest zerostack-test-render-updates-preserve-transcript-point ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0
    '((:text "first transcript" :face zs-normal)
      (:text "second transcript" :face zs-normal)))
   (goto-char (point-min))
   (search-forward "first")
   (let ((expected (point)))
     (zerostack--replace-lines
      2
      '((:text "third transcript" :face zs-normal)))
     (should (= (point) expected))
     (should (looking-back "first" (line-beginning-position))))))

(ert-deftest zerostack-test-status-refresh-preserves-transcript-point ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0
    '((:text "transcript line" :face zs-normal)))
   (goto-char (point-min))
   (search-forward "transcript")
   (let ((expected (point)))
     (zerostack--set-status "permission #8 bash")
     (should (= (point) expected))
     (should (looking-back "transcript" (line-beginning-position))))))

(ert-deftest zerostack-test-transient-notice-expires-without-clearing-status ()
  (zerostack-test--with-buffer
   (let ((zerostack-notice-timeout 0.05))
     (zerostack--set-status "permission #8 bash")
     (zerostack--set-notice "aborted")
     (let ((text (buffer-string)))
       (should (string-match-p "aborted" text))
       (should (string-match-p "permission #8 bash" text)))
     (zerostack-test--wait-until (lambda () (null zerostack--notice)) 1.0)
     (let ((text (buffer-string)))
       (should-not (string-match-p "aborted" text))
       (should (string-match-p "permission #8 bash" text))))))

(ert-deftest zerostack-test-memory-activity-appears-in-status-line ()
  (zerostack-test--with-buffer
    (zerostack--ensure-prompt)
    (zerostack--handle-event '(:type memory-activity :ops ("reflect")))
    (should (string-match-p "hindsight reflect 0s" (buffer-string)))
    (should (timerp zerostack--memory-timer))
    (zerostack--handle-event '(:type memory-activity :ops ("reflect" "saving")))
    (should (string-match-p "hindsight reflect 0s, saving 0s" (buffer-string)))
    (zerostack--handle-event '(:type memory-activity :ops nil))
    (should-not zerostack--memory-activity)
    (should-not (timerp zerostack--memory-timer))
    (should-not (string-match-p "hindsight" (buffer-string)))))

(ert-deftest zerostack-test-memory-activity-keeps-the-start-of-a-running-operation ()
  (zerostack-test--with-buffer
    (zerostack--ensure-prompt)
    (setq zerostack--memory-activity (list (cons "reflect" (- (float-time) 4.5))))
    (zerostack--handle-event '(:type memory-activity :ops ("reflect" "saving")))
    (should (equal (zerostack--memory-status-text)
                   "hindsight reflect 4s, saving 0s"))))

(ert-deftest zerostack-test-memory-status-response-shows-the-operation ()
  (zerostack-test--with-buffer
    (zerostack--ensure-prompt)
    (zerostack--handle-status
     '(:request 2 :session (:session "s" :pid 1 :title "" :cwd "/tmp"
                       :activity "running" :memory ("reflect"))))
    (should (string-match-p "hindsight reflect 0s" (buffer-string)))
    (zerostack--handle-status
     '(:request 3 :session (:session "s" :pid 1 :title "" :cwd "/tmp"
                       :activity "idle" :memory nil)))
    (should-not (string-match-p "hindsight" (buffer-string)))))

(ert-deftest zerostack-test-disconnect-clears-memory-activity ()
  (zerostack-test--with-buffer
    (zerostack--ensure-prompt)
    (zerostack--handle-event '(:type memory-activity :ops ("saving")))
    (should (string-match-p "hindsight saving" (buffer-string)))
    (zerostack-disconnect)
    (should-not zerostack--memory-activity)
    (should-not (timerp zerostack--memory-timer))
    (should-not (string-match-p "hindsight" (buffer-string)))))
(ert-deftest zerostack-test-prompt-indicates-thinking-until-done ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack-send-prompt "hello")
     (should zerostack--thinking)
     (should (string-match-p "zs thinking> " (buffer-string)))
     (zerostack--handle-form
      '(event :seq 1 :session "s" :type done :turn 1
              :input-tokens 1 :output-tokens 1))
     (should-not zerostack--thinking)
     (should (string-match-p "zs> " (buffer-string))))))

(ert-deftest zerostack-test-hindsight-render-draws-a-clickable-artifact-row ()
  (zerostack-test--with-buffer
    (zerostack--ensure-prompt)
    (zerostack--handle-event
     '(:type hindsight-render :turn 1 :replace-from 0
       :lines ((:text "◈ hindsight(15.0s) reflect → 3.4 KB in context"
                :face zs-tool
                :artifact (:kind hindsight
                           :path "/tmp/hindsight-reflect-detail.txt"
                           :mime "text/plain; charset=utf-8"
                           :bytes 120 :preview "hindsight reflect")))))
    (should (string-match-p "hindsight(15.0s) reflect" (buffer-string)))
    (goto-char (point-min))
    (search-forward "hindsight(15.0s)")
    (let ((artifact (get-text-property (- (point) 6) 'zerostack-artifact)))
      (should artifact)
      (should (equal (plist-get artifact :path) "/tmp/hindsight-reflect-detail.txt")))))

(ert-deftest zerostack-test-ready-notification-on-thinking-transition ()
  (zerostack-test--with-buffer
   (let ((zerostack-notify-on-ready t))
     (setq zerostack--session-title "Demo")
     (zerostack--set-thinking t)
     (zerostack--set-thinking nil)
     (should-not zerostack-test-notifications)
     (sit-for 0.25)
     (should (equal zerostack-test-notifications
                    '(("zerostack" "Demo needs input: ready")))))))

(ert-deftest zerostack-test-send-notification-runs-notify-send ()
  (let (processes)
    (cl-letf (((symbol-function 'executable-find)
               (lambda (program) (and (equal program "notify-send") program)))
              ((symbol-function 'start-process)
               (lambda (&rest args) (push args processes))))
      (zerostack--send-notification "zerostack" "Demo needs input: ready")
      (should (equal processes
                     '(("zerostack-notify" nil "notify-send"
                        "zerostack" "Demo needs input: ready")))))))

(ert-deftest zerostack-test-send-notification-skips-without-notify-send ()
  (let (started)
    (cl-letf (((symbol-function 'executable-find)
               (lambda (&rest _) nil))
              ((symbol-function 'start-process)
               (lambda (&rest _) (setq started t))))
      (zerostack--send-notification "zerostack" "Demo needs input: ready")
      (should-not started))))

(ert-deftest zerostack-test-loop-state-updates-prompt-and_stop_command ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack-loop-start "fix bugs" 2 "cargo test")
     (should zerostack--thinking)
     (should (equal (car (zerostack-test--sent-forms sent))
                    '(loop-start :request 1 :prompt "fix bugs" :max 2
                                 :run "cargo test")))
     (zerostack--handle-form
      '(event :seq 1 :session "s" :type loop-iteration :turn 1
              :active t :iteration 1 :label "LOOP 1/2" :max 2
              :plan "LOOP_PLAN.md" :prompt "fix bugs"))
     (should zerostack--loop-active)
     (should (string-match-p "loop LOOP 1/2" (buffer-string)))
     (should (string-match-p "zs loop thinking> " (buffer-string)))
     (zerostack--handle-form
      '(event :seq 2 :session "s" :type done :turn 1
              :input-tokens 1 :output-tokens 1))
     (should zerostack--loop-active)
     (should-not zerostack--thinking)
     (should (string-match-p "zs loop> " (buffer-string)))
     (zerostack-loop-stop)
     (let ((forms (zerostack-test--sent-forms sent)))
       (should (equal (cadr forms) '(loop-stop :request 2))))
     (zerostack--handle-form
      '(event :seq 3 :session "s" :type loop-stopped :reason stopped))
     (should-not zerostack--loop-active)
     (should-not zerostack--thinking)
     (should (string-match-p "loop stopped" (buffer-string))))))

(ert-deftest zerostack-test-permission-request-notifies-needs-input ()
  (zerostack-test--with-buffer
   (let ((zerostack-notify-on-ready t))
     (setq zerostack--session-title "Demo")
     (zerostack--handle-form
      '(event :seq 1 :session "s" :type permission-request
              :request 8 :tool "bash" :input "pwd"))
     (should (equal zerostack-test-notifications
                    '(("zerostack" "Demo needs input: permission #8 bash")))))))

(ert-deftest zerostack-test-question-request-notifies-needs-input ()
  (zerostack-test--with-buffer
   (let ((zerostack-notify-on-ready t))
     (setq zerostack--session-title "Demo")
     (zerostack--handle-form
      '(event :seq 1 :session "s" :type question-request
              :request 4 :question "  Which   color?  " :options ("Red" "Blue")))
     (should (zerostack--needs-input-p))
     (should (equal zerostack-test-notifications
                    '(("zerostack" "Demo needs input: question #4: Which color?"))))
     ;; A replayed request is not a second question.
     (zerostack--handle-form
      '(event :seq 2 :session "s" :type question-request
              :request 4 :question "  Which   color?  " :options ("Red" "Blue")))
     (should (= (length zerostack-test-notifications) 1))
     (zerostack--handle-event '(:type question-answered :request 4))
     (should-not (zerostack--needs-input-p))
     (should (= (length zerostack-test-notifications) 1)))))

(ert-deftest zerostack-test-session-title-event-updates-notification-name ()
  (zerostack-test--with-buffer
   (let ((zerostack-notify-on-ready t)
         (zerostack--session "12345678-abcd"))
     (zerostack--set-session-metadata "Old name")
     (zerostack--handle-form '(event :seq 1 :session "12345678-abcd"
                                     :type session-title :title "Latest prompt"))
     (should (equal zerostack--session-title "Latest prompt"))
     (should (string-match-p "Latest prompt" (buffer-name)))
     (zerostack--handle-form
      '(event :seq 2 :session "12345678-abcd" :type permission-request
              :request 9 :tool "bash" :input "pwd"))
     (should (equal zerostack-test-notifications
                    '(("zerostack" "Latest prompt needs input: permission #9 bash")))))))

(ert-deftest zerostack-test-board-colors-open-permission-session-as-input-needed ()
  (let ((chat (generate-new-buffer " *zerostack-open-permission-session*")))
    (unwind-protect
        (progn
          (with-current-buffer chat
            (zerostack-mode)
            (setq zerostack--session "live-session"
                  zerostack--thinking t)
            (zerostack--handle-form
             '(event :seq 1 :session "live-session" :type permission-request
                     :request 8 :tool "bash" :input "pwd")))
          (zerostack-test--with-board-buffer
           (zerostack-test--expand-project "/repo/live")
           (zerostack-board--render zerostack-test--board-snapshot)
           (goto-char (point-min))
           (search-forward "live-wt/")
           (should (eq (get-text-property (1- (point)) 'face)
                       'zerostack-board-input-face))))
      (when (buffer-live-p chat)
        (kill-buffer chat)))))

(ert-deftest zerostack-test-markdown-link-opens-url ()
  (zerostack-test--with-buffer
   (let (opened)
     (zerostack--replace-lines
      0
      '((:text "< docs" :face zs-normal
                :spans ((:text "< " :face zs-normal)
                        (:text "docs" :face zs-link
                               :url "https://example.com/docs")))))
     (goto-char (point-min))
     (search-forward "docs")
     (backward-char)
     (should (equal (get-text-property (point) 'zerostack-url)
                    "https://example.com/docs"))
     (should (eq (get-text-property (point) 'keymap) zerostack-url-map))
     (cl-letf (((symbol-function 'browse-url)
                (lambda (url &rest _) (setq opened url))))
       (zerostack-open-url-at-point))
     (should (equal opened "https://example.com/docs")))))

(ert-deftest zerostack-test-subagent-link-opens-child-session ()
  (zerostack-test--with-buffer
   (let (opened)
     (zerostack--replace-lines
      0
      '((:text "subagent session" :face zs-link
                :spans ((:text "subagent session" :face zs-link
                               :url "zerostack-session:child-id?workspace=/tmp/child%20workspace&socket=/tmp/runtime/child.sock")))))
     (goto-char (point-min))
     (cl-letf (((symbol-function 'file-exists-p) (lambda (_) t))
               ((symbol-function 'zerostack-board--open-session)
                (lambda (item) (setq opened item))))
       (zerostack-open-url-at-point))
     (should (equal (plist-get opened :id) "child-id"))
     (should (equal (plist-get opened :cwd) "/tmp/child workspace"))
     (should (equal (plist-get opened :socket) "/tmp/runtime/child.sock")))))

(ert-deftest zerostack-test-subagent-link-falls-back-after-child-exits ()
  (zerostack-test--with-buffer
   (let (opened)
     (zerostack--replace-lines
      0
      '((:text "subagent session" :face zs-link
                :spans ((:text "subagent session" :face zs-link
                               :url "zerostack-session:child-id?workspace=/tmp/child&socket=/tmp/dead.sock")))))
     (goto-char (point-min))
     (cl-letf (((symbol-function 'file-exists-p) (lambda (_) nil))
               ((symbol-function 'zerostack-board--open-session)
                (lambda (item) (setq opened item))))
       (zerostack-open-url-at-point))
     (should (equal (plist-get opened :id) "child-id"))
     (should-not (plist-get opened :socket)))))

(ert-deftest zerostack-test-markdown-image-displays-relative-to-worktree ()
  (zerostack-test--with-buffer
   (let ((zerostack--worktree-dir "/repo/") calls)
     (cl-letf (((symbol-function 'image-type-from-file-name)
                (lambda (path)
                  (and (equal path "/repo/artifacts/calibration.png") 'png)))
               ((symbol-function 'file-readable-p) (lambda (_) t))
               ((symbol-function 'image-type-available-p) (lambda (type) (eq type 'png)))
               ((symbol-function 'create-image)
                (lambda (path type &rest _)
                  (push (list path type) calls)
                  '(image :type png))))
       (zerostack--replace-lines
        0
        '((:text "< Denied calibration" :face zs-normal
                  :spans ((:text "< " :face zs-normal)
                          (:text "Denied calibration" :face zs-normal
                                 :image "artifacts/calibration.png"))))))
     (goto-char (point-min))
     (search-forward "Denied calibration")
     (backward-char)
     (should (equal (get-text-property (point) 'display) '(image :type png)))
     (should (equal calls '(("/repo/artifacts/calibration.png" png)))))))

(ert-deftest zerostack-test-markdown-image-resolves-local-paths-and-urls ()
  (dolist (case '(("artifacts/plot.png" . "/repo/artifacts/plot.png")
                  ("/tmp/plot.png" . "/tmp/plot.png")
                  ("file:///tmp/plot.png" . "/tmp/plot.png")
                  ("file://localhost/tmp/plot.png" . "/tmp/plot.png")
                  ("file:///tmp/calibration%20%C3%A9.png" . "/tmp/calibration é.png")
                  ("file:///tmp/plot%23one.png" . "/tmp/plot#one.png")
                  ("artifacts/plot%20one.png" . "/repo/artifacts/plot%20one.png")))
    (should (equal (zerostack--markdown-image-path (car case) "/repo/")
                   (cdr case)))))

(ert-deftest zerostack-test-markdown-image-rejects-nonlocal-urls ()
  (dolist (path '(nil "" "https://example.com/plot.png"
                  "data:image/png;base64,abc" "file://server/tmp/plot.png"
                  "file://user@localhost/tmp/plot.png"
                  "file://localhost:123/tmp/plot.png" "file:relative.png"
                  "file:///tmp/plot.png?download=1" "file:///tmp/plot.png#fragment"
                  "file:///tmp/plot%00.png" "/ssh:server:/tmp/plot.png"))
    (cl-letf (((symbol-function 'create-image)
               (lambda (&rest _) (ert-fail "nonlocal image must not be decoded"))))
      (should-not (zerostack--markdown-image-display path)))))

(ert-deftest zerostack-test-markdown-image-displays-file-url ()
  (zerostack-test--with-buffer
   (let (decoded)
     (cl-letf (((symbol-function 'image-type-available-p) (lambda (_) t))
               ((symbol-function 'file-readable-p)
                (lambda (path) (equal path "/tmp/calibration é.png")))
               ((symbol-function 'create-image)
                (lambda (path &rest _)
                  (setq decoded path)
                  '(image :type png))))
       (zerostack--replace-lines
        0 '((:text "Before" :face zs-normal
                   :spans ((:text "Before" :face zs-normal
                                  :image "file:///tmp/calibration%20%C3%A9.png")))))
       (goto-char (point-min))
       (search-forward "Before")
       (should (equal (get-text-property (1- (point)) 'display) '(image :type png)))
       (should (equal decoded "/tmp/calibration é.png"))))))

(ert-deftest zerostack-test-markdown-image-keeps-alt-text-when-unreadable ()
  (zerostack-test--with-buffer
   (cl-letf (((symbol-function 'image-type-from-file-name) (lambda (_) 'png))
             ((symbol-function 'file-readable-p) (lambda (_) nil))
             ((symbol-function 'create-image)
              (lambda (&rest _) (ert-fail "unreadable image must not be decoded"))))
     (zerostack--replace-lines
      0
      '((:text "< missing" :face zs-normal
                :spans ((:text "< " :face zs-normal)
                        (:text "missing" :face zs-normal :image "missing.png"))))))
   (should (string-match-p "< missing" (buffer-string)))))

(ert-deftest zerostack-test-permission-answer-refreshes-visible-board ()
  (zerostack-test--with-buffer
   (let ((refreshes 0))
     (cl-letf (((symbol-function 'zerostack-board--refresh-if-visible)
                (lambda () (setq refreshes (1+ refreshes)))))
       (zerostack--handle-form
        '(event :seq 1 :session "s" :type permission-request
                :request 8 :tool "bash" :input "pwd"))
       (should (= refreshes 1))
       (zerostack--handle-form
        '(event :seq 2 :session "s" :type permission-answered
                :request 8 :decision allow-once))
       (should (= refreshes 2))))))

(ert-deftest zerostack-test-prompt-indicates-waiting-for-permission ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack-send-prompt "hello")
     (should zerostack--thinking)
     (should (string-match-p "zs thinking> " (buffer-string)))
     (zerostack--handle-form
      '(event :seq 1 :session "s" :type permission-request
              :request 8 :tool "bash" :input "pwd"))
     (should (zerostack--pending-permissions-p))
     (should (string-match-p "permission #8 bash" (buffer-string)))
     (should-not (string-match-p "C-c C-m p to answer" (buffer-string)))
     (should (string-match-p "zs waiting for permission> " (buffer-string)))
     (should (string-match-p "permission: #8 bash" (buffer-string)))
     (should (string-match-p "allow once" (buffer-string)))
     (should (string-match-p "allow always" (buffer-string)))
     (should (string-match-p "deny" (buffer-string)))
     (zerostack--handle-form
      '(event :seq 2 :session "s" :type permission-answered
              :request 8 :decision allow-once))
     (should-not (zerostack--pending-permissions-p))
     (should zerostack--thinking)
     (should (string-match-p "zs thinking> " (buffer-string)))
     (should-not (string-match-p "waiting for permission" (buffer-string)))
     (zerostack--handle-form
      '(event :seq 3 :session "s" :type done :turn 1
              :input-tokens 1 :output-tokens 1))
     (should-not zerostack--thinking)
     (should-not (zerostack--pending-permissions-p))
     (should (string-match-p "zs> " (buffer-string))))))

(ert-deftest zerostack-test-permission-buttons-answer-and-input-excludes-row ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack--handle-form
      '(event :seq 1 :session "s" :type permission-request
              :request 8 :tool "bash" :input "pwd"
              :suggested-pattern "bash pwd"))
     (zerostack--insert-input "next prompt")
     (zerostack-send-input)
     (let ((forms (zerostack-test--sent-forms sent)))
       (should (equal (car forms) '(prompt :request 1 :text "next prompt" :queue t))))
     (goto-char (point-min))
     (search-forward "allow always")
     (let ((button (button-at (1- (point)))))
       (should button)
       (cl-letf (((symbol-function 'read-string)
                  (lambda (&rest _) "bash pwd")))
         (push-button button)))
     (let ((forms (zerostack-test--sent-forms sent)))
       (should (equal (cadr forms)
                      '(permission-answer :request 8 :decision allow-always
                                          :pattern "bash pwd")))))))

(ert-deftest zerostack-test-abort-clears-pending-permission-state ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack-send-prompt "hello")
     (zerostack--handle-form
      '(event :seq 1 :session "s" :type permission-request
              :request 8 :tool "bash" :input "pwd"))
     (should (zerostack--pending-permissions-p))
     (zerostack-abort)
     (should-not (zerostack--pending-permissions-p))
     (should-not zerostack--thinking)
     (should-not (string-match-p "permission #8" (buffer-string)))
     (let ((forms (zerostack-test--sent-forms sent)))
       (should (equal (car forms) '(prompt :request 1 :text "hello" :queue t)))
       (should (equal (cadr forms) '(abort :request 2)))))))

(ert-deftest zerostack-test-latex-preview-is-strictly-inline ()
  (zerostack-test--with-buffer
   (let ((item '(:id "inline-latex"
                     :display nil
                     :source "\\alpha + \\beta"
                     :line-start 0
                     :col-start 2
                     :line-end 0
                     :col-end 18
                     :artifact (:kind latex-source
				      :path "/tmp/math.tex")))
         calls)
     (zerostack--replace-lines
      0
      '((:text "< $\\alpha + \\beta$" :face zs-normal)))
     (cl-letf (((symbol-function 'LaTeX-mode)
                (lambda () (push 'latex-mode calls)))
               ((symbol-function 'TeX-fold-mode)
                (lambda (&optional arg) (push (list 'tex-fold-mode arg) calls)))
               ((symbol-function 'TeX-fold-buffer)
                (lambda () (push 'tex-fold-buffer calls)))
               ((symbol-function 'TeX-fold-buffer-substring)
                (lambda (&rest _) "alpha + beta"))
               ((symbol-function 'display-buffer)
                (lambda (&rest _)
                  (ert-fail "automatic LaTeX preview must stay inline")))
               ((symbol-function 'find-file-noselect)
                (lambda (&rest _)
                  (ert-fail "automatic LaTeX preview must not open source buffers")))
               ((symbol-function 'require)
                (lambda (feature &optional _filename _noerror)
                  (memq feature '(latex tex-fold)))))
       (let ((zerostack-auctex-preview t)
             (zerostack-auctex-fold t)
             (zerostack-auctex-display-buffer t))
         (zerostack--handle-latex-preview-ready (list item))))
     (let ((overlay (cl-find-if (lambda (it)
                                  (overlay-get it 'zerostack-latex))
                                (overlays-in (point-min) (point-max)))))
       (should overlay)
       (should (equal (overlay-get overlay 'display) "alpha + beta"))
       (should (equal (plist-get (overlay-get overlay 'zerostack-artifact) :path)
                      "/tmp/math.tex")))
     (should (member 'latex-mode calls))
     (should (member '(tex-fold-mode 1) calls))
     (should (member 'tex-fold-buffer calls)))))

(ert-deftest zerostack-test-latex-preview-exposes-render-error ()
  (zerostack-test--with-buffer
   (zerostack--replace-lines
    0 '((:text "< $broken$" :face zs-normal)))
   (let ((item '(:id "broken-latex"
                     :display nil
                     :source "broken"
                     :line-start 0
                     :col-start 2
                     :line-end 0
                     :col-end 10
                     :artifact (:kind latex-source :path "/tmp/broken.tex")
                     :svg-artifact nil
                     :error "latex exited with status 1")))
     (zerostack--handle-latex-preview-ready (list item))
     (let ((overlay (cl-find-if (lambda (it)
                                  (overlay-get it 'zerostack-latex))
                                (overlays-in (point-min) (point-max)))))
       (should overlay)
       (should (string-match-p "render failed: latex exited with status 1"
                               (overlay-get overlay 'help-echo)))))))

(ert-deftest zerostack-test-latex-preview-prefers-rust-svg-artifact ()
  (zerostack-test--with-buffer
   (let* ((svg "<?xml version='1.0'?>\n<svg width='10'><path fill='none'/></svg>")
          (path (make-temp-file "zs-latex-" nil ".svg" svg))
          (item `(:id "svg-latex" :source "x^2"
                   :line-start 0 :col-start 2 :line-end 0 :col-end 7
                   :artifact (:kind latex-source :path "/tmp/math.tex")
                   :svg-artifact (:kind latex-svg :path ,path)))
          (ink "#f5f5f5")
          (zerostack-auctex-preview t))
     (unwind-protect
         (cl-letf (((symbol-function 'image-type-available-p) (lambda (type) (eq type 'svg)))
                   ((symbol-function 'zerostack--face-hex)
                    (lambda (face attr _fallback)
                      (should (eq face 'zerostack-latex-face))
                      (should (eq attr :foreground))
                      ink))
                   ((symbol-function 'zerostack--latex-inline-display)
                    (lambda (&rest _) (ert-fail "SVG should avoid AUCTeX fallback"))))
           (zerostack--replace-lines 0 '((:text "< $x^2$" :face zs-normal)))
           (zerostack--handle-latex-preview-ready (list item))
           (let* ((overlay (car zerostack--latex-overlays))
                  (image (overlay-get overlay 'display)))
             (should (eq (car image) 'image))
             (should (eq (plist-get (cdr image) :type) 'svg))
             (should (eq (plist-get (cdr image) :ascent) 'center))
             (should (equal (plist-get (cdr image) :data)
                            (string-replace "<svg " "<svg fill=\"#f5f5f5\" " svg)))
             (should (equal (with-temp-buffer (insert-file-contents path) (buffer-string)) svg))
             ;; A client reload must also upgrade file-backed previews, then
             ;; recolor from memory even if the daemon has since exited.
             (overlay-put overlay 'display `(image :type svg :file ,path))
             (zerostack--refresh-latex-previews)
             (delete-file path)
             (dolist (change '((enable-theme-functions "#202020")
                               (disable-theme-functions "#f5f5f5")))
               (setq ink (cadr change))
               (run-hook-with-args (car change) 'test-theme)
               (should (equal (plist-get (cdr (overlay-get overlay 'display)) :data)
                              (string-replace "<svg " (format "<svg fill=\"%s\" " ink) svg))))
             (should (equal zerostack--latex-overlays (list overlay)))
             (should (equal (buffer-substring-no-properties (overlay-start overlay)
                                                            (overlay-end overlay)) "$x^2$"))
             (should (eq (overlay-get overlay 'face) 'zerostack-latex-face))
             (should (eq (face-attribute 'zerostack-latex-face :inherit nil 'default) 'default))
             (should-not (eq (face-attribute 'zerostack-latex-face :underline nil 'default) t))
             (should (equal (overlay-get overlay 'zerostack-artifact) (plist-get item :artifact)))))
       (when (file-exists-p path) (delete-file path))))))

(ert-deftest zerostack-test-latex-preview-skips-remote-and-unavailable-images ()
  (cl-letf (((symbol-function 'file-readable-p)
             (lambda (_) (ert-fail "Should not inspect remote artifacts"))))
    (let ((zerostack--host "coding"))
      (should-not (zerostack--latex-svg-display "/tmp/equation.svg")))
    (should-not (zerostack--latex-svg-display "/ssh:coding:/tmp/equation.svg")))
  (cl-letf (((symbol-function 'image-type-available-p) #'ignore))
    (should-not (zerostack--latex-svg-display nil "<svg></svg>"))))

(ert-deftest zerostack-test-activity-details-append-only-and-styled ()
  (let ((path (make-temp-file "zs-activity-")))
    (unwind-protect
        (with-temp-buffer
          (zerostack-activity-mode)
          (setq zerostack--activity-path path)
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region "((:text \"◈ read café.rs\" :face zs-tool))\n" nil path nil 'silent))
          (zerostack-activity-refresh)
          (should (equal (buffer-string) "◈ read café.rs\n"))
          (should (eq (get-text-property (point-min) 'face) 'zerostack-tool-face))
          (let ((prefix (buffer-substring (point-min) (point-max))))
            (zerostack-activity-refresh)
            (should (equal (buffer-substring (point-min) (point-max)) prefix))
            (let ((coding-system-for-write 'utf-8-unix))
              (write-region "((:text \"output\" :face zs-link :artifact (:kind tool-output :path \"/tmp/output\")))\n" nil path t 'silent))
            (goto-char (point-min))
            (zerostack-activity-refresh)
            (should (= (point) (point-min)))
            (should (equal (buffer-substring (point-min) (+ (point-min) (length prefix))) prefix))
            (should (equal (buffer-string) "◈ read café.rs\noutput\n"))
            (should (get-text-property (+ (point-min) (length prefix)) 'zerostack-artifact)))
          (should-not (bound-and-true-p auto-revert-mode)))
      (delete-file path))))

(ert-deftest zerostack-test-activity-details-one-row-per-call-with-on-demand-arguments ()
  (let ((path (make-temp-file "zs-activity-")))
    (unwind-protect
        (with-temp-buffer
          (zerostack-activity-mode)
          (setq zerostack--activity-path path)
          (write-region
           (concat (prin1-to-string '(:id "secret-a" :summary "bash cargo test" :arguments "{\"command\":\"cargo test\"}")) "\n"
                   (prin1-to-string '(:id "secret-b" :summary "read café.rs" :arguments "{\"path\":\"café.rs\"}")) "\n")
           nil path nil 'silent)
          (zerostack-activity-refresh)
          (should (= (count-lines (point-min) (point-max)) 2))
          (let ((second (buffer-substring (marker-position (car (plist-get (gethash "secret-b" zerostack--activity-calls) :markers))) (point-max))))
            (write-region
             (concat (prin1-to-string '(:id "secret-a" :status failed :duration-ms 1200
                                           :lines ((:text "output" :artifact (:kind tool-output :path "/tmp/test-output"))))) "\n")
             nil path t 'silent)
            (zerostack-activity-refresh)
            (should (= (count-lines (point-min) (point-max)) 2))
            (should (string-match-p "✗ failed bash cargo test \\[1.2s\\] \\[output\\] \\[details\\]" (buffer-string)))
            (should (equal second (buffer-substring (marker-position (car (plist-get (gethash "secret-b" zerostack--activity-calls) :markers))) (point-max)))))
          (should-not (string-match-p "secret-a\\|command\\|args (" (buffer-string)))
          (goto-char (point-min))
          (search-forward "[output]")
          (should (equal (plist-get (get-text-property (1- (point)) 'zerostack-artifact) :path) "/tmp/test-output"))
          (search-forward "[details]")
          (let ((button (button-at (1- (point)))))
            (cl-letf (((symbol-function 'pop-to-buffer) (lambda (&rest _) nil)))
              (zerostack--activity-details button))
            (with-current-buffer "*zerostack call details*"
              (should (string-match-p "secret-a" (buffer-string)))
              (should (string-match-p "\"command\":\"cargo test\"" (buffer-string)))))
          (write-region "(:interrupted (\"secret-b\"))\n" nil path t 'silent)
          (zerostack-activity-refresh)
          (should (string-match-p "✗ interrupted read café.rs" (buffer-string)))
          (should-not (overlays-in (point-min) (point-max))))
      (delete-file path))))

(ert-deftest zerostack-test-activity-details-compact-legacy-logs-and-keep-links ()
  (let ((path (make-temp-file "zs-activity-")))
    (unwind-protect
        (with-temp-buffer
          (zerostack-activity-mode)
          (setq zerostack--activity-path path)
          (dolist (record '(((:text "◈ bash cargo test" :face zs-tool)
                            (:text "  args (old-id): {\"command\":\"cargo test\"}" :face zs-muted))
                           ((:text "  live output" :artifact (:kind live-tool-output :path "/tmp/live")))
                           ((:text "  bash · ✓ complete (old-id)" :face zs-success)
                            (:text "output: bash (10 B) [1.2s]" :artifact (:kind tool-output :path "/tmp/output"))
                            (:text "patch" :artifact (:kind display-artifact :path "/tmp/diff"))
                            (:text ""))))
            (write-region (concat (prin1-to-string record) "\n") nil path t 'silent))
          (zerostack-activity-refresh)
          (should (= (count-lines (point-min) (point-max)) 1))
          (should (equal (buffer-string) "✓ bash cargo test [1.2s] [output] [diff] [details]\n"))
          (should (eq (get-text-property (point-min) 'face) 'success))
          (should-not (string-match-p "old-id\\|command\\|live output" (buffer-string)))
          (let ((text (buffer-string)))
            (zerostack-activity-refresh)
            (should (equal (buffer-string) text)))
          (let ((offset zerostack--activity-offset))
            (write-region "(:id \"bad\" :duration-ms -1)\n" nil path t 'silent)
            (should-error (zerostack-activity-refresh) :type 'user-error)
            (should (= zerostack--activity-offset offset))))
      (delete-file path))))

(ert-deftest zerostack-test-activity-streaming-thinking-link ()
  (let* ((path (make-temp-file "zs-log" nil nil "(:id \"a\" :summary \"bash\" :status complete)\n"))
         (text (make-temp-file "zs-thinking" nil ".txt" "sample text"))
         (name (zerostack--activity-buffer-name path)))
    (unwind-protect
        (save-window-excursion
          (zerostack--open-activity path)
          (dolist (size '(3 11))
            (write-region (format "(:id \"b\" :summary \"thinking (%d B)\" :status complete :artifact (:kind thinking :path %S))\n" size text) nil path t 'silent)
            (with-temp-buffer
              (zerostack--handle-event
               `(:type activity-row :message-index 1 :lines ((:artifact (:kind activity-log :path ,path)))))))
          (should (equal (buffer-substring-no-properties (point-min) (point-max))
                         "✓ bash\n◇ thinking (11 B)\n"))
          (goto-char (point-min))
          (search-forward "think")
          (call-interactively (key-binding (kbd "RET")))
          (should (equal (buffer-string) "sample text")))
      (when (get-buffer name) (kill-buffer name))
      (when (get-file-buffer text) (kill-buffer (get-file-buffer text)))
      (delete-file path)
      (delete-file text))))

(ert-deftest zerostack-test-activity-details-handle-partial-and-invalid-records ()
  (let ((path (make-temp-file "zs-activity-")))
    (unwind-protect
        (with-temp-buffer
          (zerostack-activity-mode)
          (setq zerostack--activity-path path)
          (write-region "((:text \"partial" nil path nil 'silent)
          (zerostack-activity-refresh)
          (should (= zerostack--activity-offset 0))
          (should (string-empty-p (buffer-string)))
          (write-region "\" :face zs-muted))\n" nil path t 'silent)
          (zerostack-activity-refresh)
          (should (equal (buffer-string) "partial\n"))
          (let ((offset zerostack--activity-offset))
            (write-region "((:text 42))\n" nil path t 'silent)
            (should-error (zerostack-activity-refresh) :type 'user-error)
            (should (= zerostack--activity-offset offset)))
          (setq zerostack--activity-path (concat path ".missing"))
          (should-error (zerostack-activity-refresh) :type 'file-error))
      (delete-file path))))

(ert-deftest zerostack-test-artifact-at-point-opens-file ()
  (zerostack-test--with-buffer
   (let (opened)
     (zerostack--replace-lines
      0
      `((:text "open output" :face zs-link
               :artifact ,zerostack-test--tool-artifact)))
     (goto-char (point-min))
     (cl-letf (((symbol-function 'find-file)
                (lambda (path) (setq opened path))))
       (zerostack-open-artifact-at-point))
     (should (equal opened "/tmp/zerostack-tool.txt")))))

(ert-deftest zerostack-test-end-to-end-socket-roundtrip ()
  (let* ((dir (make-temp-file "zerostack-emacs-e2e" t))
         (socket (expand-file-name "sock" dir))
         (received nil)
         (line-buffer "")
         (server nil)
         (connections nil))
    (cl-labels
        ((send
           (proc form)
           (process-send-string proc (concat (prin1-to-string form) "\n")))
         (request
           (form)
           (plist-get (cdr form) :request))
         (handle
           (proc form)
           (push form received)
           (pcase (car-safe form)
             ('hello
              (send proc `(ready :protocol 1 :session "e2e" :pid 123 :socket ,socket))
              (send proc `(ok :request ,(request form) :protocol 1 :session "e2e"
                              :pid 123 :cols ,(plist-get (cdr form) :cols)
                              :socket ,socket)))
             ('attach
              (send proc '(event :seq 1 :session "e2e" :type session-render
                                 :replace-from 0
                                 :lines ((:text "attached" :face zs-heading)))))
             ('render
              (send proc '(event :seq 2 :session "e2e" :type session-render
                                 :replace-from 0
                                 :lines ((:text "rendered" :face zs-normal)))))
             ('set-view
              (send proc `(ok :request ,(request form)
                              :cols ,(plist-get (cdr form) :cols))))
             ('prompt
              (send proc '(event :seq 3 :session "e2e" :type user-render
                                 :turn 1 :replace-from 1
                                 :lines ((:text "> hi" :face zs-user))))
              (send proc `(event :seq 4 :session "e2e" :type assistant-render
                                 :turn 1 :replace-from 2
                                 :lines ((:text "< answer $x^2$" :face zs-normal
						:artifact ,zerostack-test--tool-artifact
						:latex (,zerostack-test--latex-item)))))
              (send proc `(event :seq 5 :session "e2e" :type tool-result
                                 :turn 1 :name "bash" :chars 17 :preview "ok"
                                 :artifact ,zerostack-test--tool-artifact))
              (send proc `(event :seq 6 :session "e2e" :type latex-preview-ready
                                 :turn 1 :items (,zerostack-test--latex-item)))
              (send proc '(event :seq 7 :session "e2e" :type done
                                 :turn 1 :input-tokens 10 :output-tokens 2)))
             ('compact
              (send proc '(event :seq 8 :session "e2e" :type session-render
                                 :replace-from 0
                                 :lines ((:text "compacted" :face zs-muted))))
              (send proc `(ok :request ,(request form) :compacted nil :messages 0
                              :saved-tokens 0 :message "no-op")))
             ('abort
              (send proc '(event :seq 9 :session "e2e" :type aborted))
              (send proc `(ok :request ,(request form) :aborted nil)))
             ('permission-answer
              (send proc `(event :seq 10 :session "e2e" :type permission-answered
                                 :request ,(request form)
                                 :decision ,(plist-get (cdr form) :decision))))
             ('list-sessions
              (send proc `(sessions :request ,(request form)
                                    :items ((:session "e2e" :pid 123 :cwd ,dir
						      :model "test-model" :provider "test"
						      :created-at "now" :updated-at "now"
						      :title "e2e" :protocol 1 :socket ,socket)))))
             ('status
              (send proc `(status :request ,(request form)
                                  :session (:session "e2e" :pid 123 :cwd ,dir
						     :model "test-model" :provider "test"
						     :created-at "now" :updated-at "now"
						     :title "e2e" :protocol 1 :socket ,socket))))))
         (filter
           (proc chunk)
           (push proc connections)
           (let* ((combined (concat line-buffer chunk))
                  (parts (split-string combined "\n")))
             (setq line-buffer (car (last parts)))
             (dolist (line (butlast parts))
               (unless (string-empty-p line)
                 (handle proc (car (read-from-string line))))))))
      (unwind-protect
          (progn
            (setq server
                  (make-network-process
                   :name "zerostack-e2e-server"
                   :family 'local
                   :service socket
                   :server t
                   :filter #'filter
                   :noquery t))
            (zerostack-test--with-buffer
             (setq zerostack-auctex-preview nil)
             (zerostack--connect-buffer socket)
             (zerostack-test--wait-until
              (lambda () (>= (length received) 3)))

             (zerostack-render)
             (zerostack-set-view 90)
             (zerostack-send-prompt "hi")
             (zerostack-test--wait-until
              (lambda ()
                (and (cl-find "/tmp/zerostack-tool.txt" zerostack--artifacts
                              :key (lambda (artifact) (plist-get artifact :path))
                              :test #'equal)
                     (gethash "turn-1-latex-1" zerostack--latex-items))))
             (zerostack-compact "keep details")
             (zerostack-abort)
             (zerostack-permission-answer 8 'allow-once)
             (zerostack-request-sessions 1)
             (zerostack-request-status)

             (zerostack-test--wait-until
              (lambda () (>= (length received) 11)))
             (zerostack-test--wait-until
              (lambda () (string-match-p "status: e2e" (buffer-string))))

             (let ((forms (nreverse received)))
               (should (equal (mapcar #'car forms)
                              '(hello attach status render set-view prompt compact abort
                                      permission-answer list-sessions status)))
               (should (equal (nth 5 forms) '(prompt :request 6 :text "hi" :queue t)))
               (should (equal (nth 6 forms)
                              '(compact :request 7 :instructions "keep details")))
               (should (equal (nth 8 forms)
                              '(permission-answer :request 8 :decision allow-once))))
             (should (equal zerostack--session "e2e"))
             (should (string-match-p "\\*zerostack: e2e @ " (buffer-name)))
             (should (string-match-p (regexp-quote (file-name-nondirectory dir))
                                     (buffer-name)))
             (should-not zerostack--artifacts)
             (should (= 0 (hash-table-count zerostack--latex-items)))))
        (dolist (proc (delete-dups connections))
          (when (process-live-p proc)
            (delete-process proc)))
        (when (process-live-p server)
          (delete-process server))
        (delete-directory dir t)))))

(ert-deftest zerostack-test-session-search-renders-and-opens-session ()
  (with-temp-buffer
    (zerostack-session-search-mode)
    (zerostack-session-search--render
     '(zerostack-session-search
       :version 1
       :query "authentication"
       :results ((:id "session-id"
                  :title "Authentication work"
                  :cwd "/repo"
                  :updated-at "2026-09-21T00:00:00Z"
                  :score 0.75
                  :text "Auth is resolved in auth.rs."))))
    (should (= (point) (point-min)))
    (should (string-match-p "Session session-  Authentication work" (buffer-string)))
    (should (string-match-p "relevance 0.750" (buffer-string)))
    (should (string-match-p (make-string 72 ?─) (buffer-string)))
    (search-forward "Authentication work")
    (backward-char)
    (should (equal (plist-get (get-text-property (point) 'zerostack-session-search-result) :id)
                   "session-id"))
    (let (opened)
      (cl-letf (((symbol-function 'zerostack-board--open-session)
                 (lambda (item) (setq opened item))))
        (zerostack-session-search-open-at-point))
      (should (equal (plist-get opened :id) "session-id"))
      (should (equal (plist-get opened :cwd) "/repo")))))

(ert-deftest zerostack-test-fast-mode-sends-valid-commands-only ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (dolist (state '("on" "off" "status" nil))
       (zerostack-fast-mode state))
     (should (equal (mapcar (lambda (form) (plist-get (cdr form) :state))
                           (zerostack-test--sent-forms (copy-sequence sent)))
                    '("on" "off" "status" "toggle")))
     (should-error (zerostack-fast-mode "invalid") :type 'user-error)
     (should (= (length sent) 4)))))

(ert-deftest zerostack-test-fast-mode-status-reconnect-and-events-update-prompt ()
  (zerostack-test--with-buffer
   (zerostack--handle-status '(:session (:provider "openai-codex" :model "gpt-5.5"
                                                 :fast-mode-available t :fast-mode t)))
   (should zerostack--fast-mode)
   (should (string-match-p "fast (requested)" (zerostack--prompt-prefix)))
   (zerostack--handle-event '(:type fast-mode :fast-mode-available t :fast-mode nil))
   (should-not zerostack--fast-mode)
   (should-not (string-match-p "fast (requested)" (zerostack--prompt-prefix)))
   (zerostack--handle-ok '(:provider "anthropic" :model "claude"
                                   :fast-mode-available nil :fast-mode nil))
   (should-not zerostack--fast-mode-available)
   (zerostack--handle-ok '(:provider "openai-codex" :model "gpt-5.4"
                                   :fast-mode-available t :fast-mode t))
   (should zerostack--fast-mode-available)
   (should zerostack--fast-mode)))

(ert-deftest zerostack-test-fast-mode-status-does-not-clear-running-state ()
  (zerostack-test--with-buffer
   (zerostack--set-thinking t)
   (zerostack--handle-ok '(:fast-mode-available t :fast-mode t :message "Fast mode: on"))
   (should zerostack--thinking)))

(ert-deftest zerostack-test-fork-index-validation ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (zerostack-fork)
     (zerostack-fork 0)
     (zerostack-fork 7)
     (let ((forms (zerostack-test--sent-forms (copy-sequence sent))))
       (should (equal (mapcar (lambda (form) (plist-get (cdr form) :index)) forms)
                      '(nil 0 7))))
     (dolist (index '(-1 "2" 1.5))
       (should-error (zerostack-fork index) :type 'user-error))
     (should (= (length sent) 3)))))

(ert-deftest zerostack-test-fork-prefix-uses-message-at-point ()
  (zerostack-test--with-buffer
   (let ((current-prefix-arg '(4)) sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (cl-letf (((symbol-function 'zerostack--message-index-at-point) (lambda () 5)))
       (call-interactively #'zerostack-fork))
     (should (= (plist-get (cdr (car (zerostack-test--sent-forms sent))) :index) 5)))))

(ert-deftest zerostack-test-fork-response-loads-draft-only-in-new-buffer ()
  (zerostack-test--with-buffer
   (let ((source (current-buffer))
         (fork (generate-new-buffer " *zerostack-indexed-fork*")))
     (unwind-protect
         (progn
           (with-current-buffer fork (zerostack-mode))
           (cl-letf (((symbol-function 'zerostack) (lambda (&rest _) (set-buffer fork) fork)))
             (zerostack--handle-ok '(:fork-session "fork-id" :fork-cwd "/project/"
                                    :fork-text "edit this prompt" :fork-files ("/tmp/draft.png"))))
           (should (eq (current-buffer) source))
           (should-not zerostack--fork-files)
           (should-not (string-match-p "edit this prompt" (buffer-string)))
           (with-current-buffer fork
             (should (equal zerostack--fork-files '("/tmp/draft.png")))
             (should (string-match-p "edit this prompt" (buffer-string)))))
       (kill-buffer fork)))))

(ert-deftest zerostack-test-fork-ready-attaches-draft-media-once ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--fork-files '("/tmp/draft.png")
           zerostack--send-function (lambda (line) (push line sent)))
     (cl-letf (((symbol-function 'zerostack--dedupe-current-chat-buffer) (lambda () nil))
               ((symbol-function 'zerostack--rename-chat-buffer) #'ignore))
       (dotimes (_ 2)
         (zerostack--handle-ready '(:protocol 1 :session "fork-id" :pid 1 :socket "/tmp/fork.sock"))))
     (let ((forms (zerostack-test--sent-forms (copy-sequence sent))))
       (should (= (length forms) 1))
       (should (eq (caar forms) 'file-add))
       (should (equal (plist-get (cdar forms) :path) "/tmp/draft.png")))
     (should-not zerostack--fork-files))))

(defun zerostack-test--btw-command (form id)
  "Decode the native command wrapped in FORM and check its owner ID."
  (should (eq (car form) 'btw-send))
  (should (eq (plist-get (cdr form) :target) id))
  (read (plist-get (cdr form) :line)))

(ert-deftest zerostack-btw-native-rendering-without-a-session-or-second-connection ()
  (zerostack-test--with-buffer
    (let ((chat (current-buffer)) (original (buffer-string)) displayed sent side)
      (setq zerostack--thinking t zerostack--status "busy" zerostack--cols 88
            zerostack--session "source" zerostack--socket "/tmp/main.sock"
            zerostack--send-function
            (lambda (line)
              (should (buffer-live-p displayed))
              (should (eq chat (current-buffer)))
              (push (read line) sent)))
      (unwind-protect
          (cl-letf (((symbol-function 'display-buffer) (lambda (buf &rest _) (setq displayed buf)))
                    ((symbol-function 'zerostack--html-capable-p) (lambda () t))
                    ((symbol-function 'zerostack--connect-buffer) (lambda (_) (ert-fail "New socket"))))
            (setq side (zerostack-btw "Which file?"))
            (should (eq displayed side))
            (should (equal sent '((btw :request 1 :buffer t))))
            (with-current-buffer side
              (should (derived-mode-p 'zerostack-mode))
              (should (eq (key-binding (kbd "RET")) #'zerostack-send-input))
              (should (eq (key-binding (kbd "C-c C-o")) #'zerostack-open-artifact-at-point))
              (should (string-match-p "Which file?" (buffer-string)))
              (should (eq (get-text-property (point-min) 'face) 'zerostack-user-face)))
            (zerostack--handle-form '(btw :request 1 :form (ready :protocol 1)))
            (let ((attach (zerostack-test--btw-command (cadr sent) 1)))
              (should (eq (car attach) 'attach))
              (should (= (plist-get (cdr attach) :cols) 88))
              (should (plist-get (cdr attach) :html)))
            (zerostack--handle-form '(btw :request 1 :form (event :type session-render :lines nil)))
            (zerostack--handle-form '(btw :request 1 :form (status :request 2 :session (:activity "idle" :model "test"))))
            (should (equal (zerostack-test--btw-command (car sent) 1)
                           '(prompt :request 3 :text "Which file?" :queue t)))
            (zerostack--handle-form
             '(btw :request 1 :form (event :type tool-render :replace-from 0 :lines
                                    ((:text "2 calls [activity]" :message-index 1 :face zs-tool
                                            :artifact (:kind activity-log :path "/tmp/btw/log"))))))
            (zerostack--handle-form
             '(btw :request 1 :form (event :type assistant-render :replace-from 1 :lines
                                    ((:text "Answer" :face zs-heading)
                                     (:spans ((:text "file" :face zs-bold) (:text " foo.rs" :face zs-code)))))))
            (zerostack--handle-form '(btw :request 1 :form (event :type done :tokens 32)))
            (with-current-buffer side
              (should-not (or zerostack--session zerostack--socket zerostack--pid zerostack--process))
              (should (get-text-property (point-min) 'zerostack-activity-artifact))
              (dolist (face '(zerostack-heading-face zerostack-bold-face zerostack-code-face))
                (should (text-property-any (point-min) (point-max) 'face face)))
              (should (= zerostack--tokens 32))
              (should-not zerostack--thinking)
              (zerostack-send-prompt "Follow up\n\"quote\"")
              (should (equal (plist-get (cdr (zerostack-test--btw-command (car sent) 1)) :text)
                             "Follow up\n\"quote\"")))
            (should-not (assq 'prompt sent))
            (should (equal original (buffer-string)))
            (should zerostack--thinking)
            (should (equal "busy" zerostack--status))
            (should-not zerostack--tokens))
        (when (buffer-live-p side) (kill-buffer side))))))

(ert-deftest zerostack-btw-routes-permissions-questions-and-close-by-buffer ()
  (zerostack-test--with-buffer
    (let (sent side other)
      (setq zerostack--thinking t zerostack--host "dev" zerostack--session "parent"
            zerostack--send-function (lambda (line) (push (read line) sent)))
      (unwind-protect
          (cl-letf (((symbol-function 'display-buffer) #'ignore))
            (setq side (zerostack-btw "Run it") other (zerostack-btw "Other"))
            (dolist (id '(2 1))
              (zerostack--handle-form `(btw :request ,id :form (ready :protocol 1)))
              (zerostack--handle-form `(btw :request ,id :form (status :request 2 :session (:activity "idle")))))
            (zerostack--handle-form '(btw :request 1 :form (event :type permission-request :request 5 :tool "bash" :input "npm test")))
            (with-current-buffer side
              (should (equal zerostack--host "dev"))
              (should (equal (zerostack--handoff-session) "parent"))
              (should (string-match-p "allow once" (buffer-string)))
              (zerostack-permission-answer 5 'allow-once)
              (should (equal (zerostack-test--btw-command (car sent) 1) '(permission-answer :request 5 :decision allow-once))))
            (zerostack--handle-form '(btw :request 1 :form (event :type permission-answered :request 5)))
            (zerostack--handle-form '(btw :request 1 :form (event :type question-request :request 6 :question "Which?")))
            (with-current-buffer side (zerostack--question-send "that"))
            (should (equal (zerostack-test--btw-command (car sent) 1) '(question-answer :request 6 :decision answer :text "that")))
            (should-not (zerostack--needs-input-p))
            (should-not (with-current-buffer other (zerostack--needs-input-p)))
            (zerostack-btw-cancel)
            (should (eq (car (zerostack-test--btw-command (car sent) 2)) 'abort))
            (kill-buffer side)
            (should (equal (car sent) '(btw-close :target 1)))
            (should (equal zerostack--btw-sides (list (cons 2 other))))
            (zerostack--handle-form '(btw :request 1 :form (event :type done :tokens 987)))
            (should-not zerostack--tokens)
            (should-not (buffer-local-value 'zerostack--tokens other))
            (should zerostack--thinking)
            (with-current-buffer other (fundamental-mode))
            (should (equal (car sent) '(btw-close :target 2)))
            (should-not zerostack--btw-sides))
        (dolist (buf (list side other)) (when (buffer-live-p buf) (kill-buffer buf)))))))

(ert-deftest zerostack-btw-rejected-or-cancelled-startup-never-submits-to-the-parent ()
  (zerostack-test--with-buffer
    (let (sent sides)
      (setq zerostack--send-function (lambda (line) (push (read line) sent)))
      (unwind-protect
          (cl-letf (((symbol-function 'display-buffer) #'ignore)
                    ((symbol-function 'zerostack--connect-buffer) (lambda (_) (ert-fail "late attachment"))))
            (push (zerostack-btw "one") sides)
            (zerostack--handle-form '(error :request 1 :message "launch failed"))
            (should (string-match-p "launch failed" (with-current-buffer (car sides) (buffer-string))))
            (should-not zerostack--btw-sides)
            (push (zerostack-btw "two") sides)
            (with-current-buffer (car sides) (call-interactively (key-binding (kbd "C-c C-c"))))
            (should (equal (car sent) '(btw-close :target 2)))
            (zerostack--handle-form '(btw :request 2 :form (ready :protocol 1)))
            (push (zerostack-btw "three") sides)
            (zerostack--btw-disconnected)
            (should-not zerostack--btw-sides)
            (should-not (assq 'prompt sent))
            (dolist (buf sides)
              (should-not (buffer-local-value 'zerostack--initial-prompt buf))
              (should-not (buffer-local-value 'zerostack--btw-source buf))))
        (mapc #'kill-buffer sides)))))

(ert-deftest zerostack-standalone-menu-is-usable-without-packages ()
  (dolist (entry zerostack--commands) (should (commandp (cdr entry))))
  (dolist (name '("queue" "btw" "shell" "mode" "rename" "history" "retry" "worktree-merge"))
    (should (assoc name zerostack--commands)))
  (dolist (name '("init" "review" "advisor" "memory"))
    (should-not (assoc name zerostack--commands))))

(ert-deftest zerostack-retains-unaccepted-input-and-recovers-rejected-prompts ()
  (zerostack-test--with-buffer
   (goto-char (point-max))
   (insert "original")
   (setq zerostack--send-function nil)
   (should-error (zerostack-send-input) :type 'user-error)
   (should (string-match-p "original" (buffer-string)))
   (setq zerostack--send-function #'ignore)
   (zerostack-send-input)
   (let ((id zerostack--request-counter))
     (zerostack--handle-error (list :request id :message "busy"))
     (should (string-match-p "original" (buffer-string)))
     (zerostack-send-input)
     (zerostack--handle-ok (list :request zerostack--request-counter :queued 1))
     (should-not zerostack--unacknowledged))))

(ert-deftest zerostack-rejected-followup-does-not-dismiss-active-work ()
  (zerostack-test--with-buffer
   (setq zerostack--send-function #'ignore zerostack--loop-active t)
   (zerostack--handle-event '(:type permission-request :request 8 :tool "bash" :input "pwd"))
   (zerostack-send-prompt "deferred")
   (zerostack--handle-error (list :request zerostack--request-counter :message "busy"))
   (should zerostack--loop-active)
   (should (zerostack--pending-permissions-p))
   (should (string-match-p "deferred" (buffer-string)))))

(ert-deftest zerostack-disconnect-recovers-only-unacknowledged-prompts-in-order ()
  (zerostack-test--with-buffer
   (setq zerostack--send-function #'ignore)
   (zerostack-send-prompt "accepted")
   (zerostack--handle-ok (list :request zerostack--request-counter :turn 1))
   (zerostack-send-prompt "one")
   (zerostack--handle-ok (list :request zerostack--request-counter :decision 'allow-once))
   (zerostack-send-prompt "two")
   (zerostack--insert-input "draft")
   (zerostack-disconnect)
   (should (equal (buffer-substring-no-properties zerostack--input-marker
                                                 zerostack--controls-start-marker)
                  "draft one\ntwo"))
   (should-not zerostack--unacknowledged)))

(ert-deftest zerostack-terminal-resize-follows-window-and-bounds-very-narrow-columns ()
  (zerostack-test--with-buffer
   (save-window-excursion
     (switch-to-buffer (current-buffer))
     (dolist (columns '(80 132 14))
       (cl-letf (((symbol-function 'window-body-width) (lambda (&rest _) columns)))
         (zerostack--terminal-resize (selected-frame))
         (should (= zerostack--cols (max 20 (1- columns)))))))))

(ert-deftest zerostack-worktree-merge-requires-clean-checkouts-and-explicit-confirmation ()
  (zerostack-test--with-buffer
   (let ((dirty "/main") confirm merged)
     (cl-letf (((symbol-function 'zerostack--worktree-pair) (lambda () '("/topic" "/main")))
               ((symbol-function 'yes-or-no-p) (lambda (&rest _) confirm))
               ((symbol-function 'zerostack-board--call-git)
                (lambda (dir action &rest args)
                  (pcase action
                    ("branch" (file-name-nondirectory dir))
                    ("status" (if (equal dirty dir) " M changed" ""))
                    ("merge" (setq merged (cons dir args)) "merged")
                    (_ (ert-fail action))))))
       (should-error (zerostack-worktree-merge) :type 'user-error)
       (setq dirty "/topic")
       (should-error (zerostack-worktree-merge) :type 'user-error)
       (setq dirty nil)
       (zerostack-worktree-merge)
       (should-not merged)
       (setq confirm t)
       (zerostack-worktree-merge)
       (should (equal merged '("/main" "--no-edit" "--" "topic")))))))

(ert-deftest zerostack-standalone-initial-prompt-is-sent-once-after-attach ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--initial-prompt "!literal\n--eval"
           zerostack--metadata-status-request 42
           zerostack--send-function (lambda (line) (push line sent)))
     (dotimes (_ 2) (zerostack--handle-status '(:request 42 :session (:activity "idle"))))
     (should (= (length sent) 1))
     (should (equal (plist-get (cdar (zerostack-test--sent-forms sent)) :text) "!literal\n--eval")))))

(ert-deftest zerostack-file-completion-uses-only-draft-and-keeps-at-sign ()
  (zerostack-test--with-buffer
   (goto-char (point-max))
   (insert "@src/")
   (pcase-let ((`(,start ,end ,table . ,_) (zerostack--file-completion)))
     (should (eq table #'completion-file-name-table))
     (should (equal (buffer-substring-no-properties start end) "src/")))
   (insert " name@example")
   (should-not (zerostack--file-completion))))

(ert-deftest zerostack-test-fork-menu-offers-command ()
  (zerostack-test--with-buffer
   (let (sent)
     (setq zerostack--send-function (lambda (line) (push line sent)))
     (cl-letf (((symbol-function 'completing-read)
                (lambda (_prompt choices &rest _)
                  (should (member "fork" choices)) "fork")))
       (zerostack--command-menu-fallback))
     (should (eq (caar (zerostack-test--sent-forms sent)) 'fork)))))

(ert-deftest zerostack-test-copy-inline-image-at-point ()
  (let ((path (make-temp-file "zerostack-copy-" nil ".png"))
        copies)
    (unwind-protect
        (dolist (mode '(zerostack-mode zerostack-archive-mode))
          (with-temp-buffer
            (funcall mode)
            (let ((inhibit-read-only t)
                  (start (point)))
              (insert (propertize "preview" 'display `(image :type png :file ,path)))
              (should (eq (key-binding (kbd "M-w")) #'kill-ring-save))
              (cl-letf (((symbol-function 'zerostack--copy-image-file)
                         (lambda (&rest args) (push args copies))))
                (call-interactively #'zerostack-copy-image)
                (goto-char start)
                (call-interactively #'zerostack-copy-image)))))
      (delete-file path))
    (should (equal copies (make-list 4 (list path "image/png"))))))

(ert-deftest zerostack-test-copy-image-rejects-text ()
  (with-temp-buffer
    (insert "Caption")
    (should-error (zerostack-copy-image) :type 'user-error)))

(ert-deftest zerostack-board-groups-missing-directories-for-relink ()
  (with-temp-buffer
    (zerostack-board--insert-missing-directories
     '((:path "/old/repo" :sessions ((:title "First") (:title "Second")))
       (:path "/old/repo/docs" :sessions ((:title "Docs")))
       (:path "/old/repos" :sessions ((:title "Other")))))
    (goto-char (point-min))
    (should (search-forward "/old/repo (2 sessions)" nil t))
    (cl-letf (((symbol-function 'zerostack-board--relink)
               (lambda (&rest args) args)))
      (search-forward "Relink…")
      (should (equal (button-activate (button-at (1- (point)))) '("/old/repo" 2 nil)))
      (search-forward "Relink directory tree…")
      (should (equal (button-activate (button-at (1- (point)))) '("/old/repo" 3 t))))))

(ert-deftest zerostack-remote-board-independent-snapshots-and-host-scoped-actions ()
  (zerostack-test--with-board-buffer
   (let ((local '(zerostack-board :ssh-hosts ("lab" "down" "lab")))
         (data "(zerostack-board :ssh-hosts (\"other\") :loose-workspaces
                ((:path \"/same\" :sessions ((:id \"one\" :cwd \"/same/sub\" :title \"Only on lab\"
                 :socket \"/same/sock\" :pid 1234 :activity \"idle\" :alive t)))))")
         requests calls)
     (cl-letf (((symbol-function 'zerostack--remote-request)
                (lambda (host args callback &optional _cwd)
                  (push (cons host callback) requests) (push args calls) 'running))
               ((symbol-function 'zerostack-connect)
                (lambda (&rest _) (should (equal default-directory "/ssh:lab:/same/sub/")))))
       (zerostack-board--apply-snapshot local)
       (zerostack-board--apply-snapshot local)
       (should (= (length requests) 2))
       (funcall (cdr (assoc "lab" requests)) data nil)
       (goto-char (point-min)) (search-forward "Only on lab") (backward-char)
       (should (equal (plist-get (zerostack-board--item-at-point) :host) "lab"))
       (zerostack-board-open-at-point)
       (should-error (zerostack-board-trash-at-point) :type 'user-error)
       (funcall (cdr (assoc "down" requests)) "" "timed out")
       (should (looking-at "b"))
       (should (string-match-p "unreachable" (buffer-string)))
       (should (equal (length requests) 2))
       (zerostack-board-toggle-machine)
       (should-not (string-match-p "Only on lab" (buffer-string)))
       (zerostack-board-toggle-machine)
       (zerostack-board--apply-snapshot local)
       (funcall (cdr (assoc "lab" requests)) "" "lost connection")
       (should (string-match-p "stale" (buffer-string)))
       (should (string-match-p "Only on lab" (buffer-string)))
       (zerostack-board--apply-snapshot '(zerostack-board))
       (funcall (cdr (assoc "down" requests)) data nil)
       (should-not (string-match-p "Only on lab" (buffer-string)))))))

(ert-deftest zerostack-remote-host-is-part-of-buffer-identity ()
  (let ((local (generate-new-buffer " *zs local*"))
        (remote (generate-new-buffer " *zs remote*")))
    (unwind-protect
        (progn
          (dolist (b (list local remote))
            (with-current-buffer b
              (zerostack-mode)
              (setq zerostack--session "same" zerostack--socket "/same/sock")))
          (with-current-buffer remote
            (setq zerostack--host "lab")
            (zerostack--handle-status '(:session (:title "Task" :cwd "/repo/sub")))
            (should (equal default-directory "/ssh:lab:/repo/sub/"))
            (should (string-match-p "\\[lab\\]" (buffer-name)))
            (should-not (zerostack--dedupe-current-chat-buffer))
            (should (eq (zerostack--find-chat-buffer "same") remote)))
          (should (eq (zerostack--find-chat-buffer nil "/same/sock") local))
          (should-not (zerostack--find-chat-buffer "same" nil nil "other")))
      (dolist (b (list local remote)) (when (buffer-live-p b) (kill-buffer b))))))

(ert-deftest zerostack-directory-host-keeps-user-at-host ()
  (let ((default-directory "/ssh:bianca2@bianca-work:/home/bianca2/"))
    (should (equal (zerostack--directory-host) "bianca2@bianca-work")))
  (let ((default-directory "/ssh:lab:/srv/app/"))
    (should (equal (zerostack--directory-host) "lab")))
  (let ((default-directory "/tmp/"))
    (should-not (zerostack--directory-host)))
  (let ((default-directory "/scp:lab:/srv/app/"))
    (should-error (zerostack--directory-host) :type 'user-error))
  (should (equal (zerostack--host-path "bianca2@bianca-work" "/srv/app")
                 "/ssh:bianca2@bianca-work:/srv/app")))

(ert-deftest zerostack-remote-create-on-empty-machine ()
  (zerostack-test--with-board-buffer
   (let ((zerostack-board--machines (list (make-zerostack-machine :host "lab" :snapshot '(zerostack-board))))
         workspace)
     (zerostack-board--render '(zerostack-board))
     (goto-char (point-min)) (search-forward "▾ lab")
     (cl-letf (((symbol-function 'read-directory-name)
                (lambda (_ base &rest _)
                  (should (equal base "/ssh:lab:~/")) "/ssh:lab:/repo/"))
               ((symbol-function 'zerostack-board--create-session)
                (lambda (item) (setq workspace item))))
       (zerostack-board-create-at-point)
       (should (equal workspace '(:host "lab" :path "/repo/")))))))

(ert-deftest zerostack-remote-create-resume-restart-use-native-directory ()
  (let (launched chat)
    (unwind-protect
        (cl-letf (((symbol-function 'pop-to-buffer) (lambda (b &rest _) (setq chat b)))
                  ((symbol-function 'zerostack--remote-request)
                   (lambda (host args _callback &optional cwd) (push (list host cwd args) launched) nil))
                  ((symbol-function 'signal-process) (lambda (&rest _) (ert-fail "local signal"))))
          (zerostack-board--create-session '(:host "lab" :path "/path 'with spaces"))
          (should (equal (pop launched) '("lab" "/path 'with spaces" ("--emacs-launch"))))
          (kill-buffer chat)
          (zerostack-board--open-session '(:host "lab" :id "abc" :cwd "/work/child"))
          (should (equal (pop launched) '("lab" "/work/child" ("emacs-open" "abc"))))
          (with-current-buffer chat
            (setq zerostack--pid 1234)
            (zerostack-restart-daemon))
          (should (equal (pop launched) '("lab" "/work/child" ("emacs-control" "abc" "1234" "--restart" "--idle-only")))))
      (when (buffer-live-p chat) (kill-buffer chat)))))

(ert-deftest zerostack-remote-stop-and-detached-restart-do-not-signal-local-pids ()
  (zerostack-test--with-board-buffer
   (let ((session '(:host "lab" :id "abc" :pid 1234 :cwd "/remote" :alive t :activity "idle"))
         (zerostack--host "lab") stop restart)
     (cl-letf (((symbol-function 'signal-process) (lambda (&rest _) (ert-fail "local signal")))
               ((symbol-function 'yes-or-no-p) (lambda (&rest _) t))
               ((symbol-function 'zerostack-board--remote-action)
                (lambda (host args) (setq stop (cons host args))))
               ((symbol-function 'zerostack--remote-start)
                (lambda (args) (setq restart (list zerostack--host default-directory args))
                  (kill-buffer (current-buffer)))))
       (zerostack-board--stop-session session)
       (zerostack--restart-detached-session session)
       (should (equal stop '("lab" "emacs-control" "abc" "1234")))
       (should (equal restart '("lab" "/ssh:lab:/remote/" ("emacs-control" "abc" "1234" "--restart" "--idle-only"))))))))

(ert-deftest zerostack-remote-transcript-spans-use-image-only-as-fallback ()
  (zerostack-test--with-buffer
   (setq-local zerostack--host "lab")
   (zerostack--replace-lines
    0 '((:text "Plain reply PlotDocs" :face zs-normal
         :spans ((:text "Plain reply ")
                 (:text "Plot" :image "plot.png")
                 (:text "Docs" :image "icon.png" :url "https://example.com")))))
   (goto-char (point-min))
   (should (looking-at "Plain reply PlotDocs"))
   (should-not (get-text-property (point) 'zerostack-url))
   (search-forward "Plot")
   (should (equal (get-text-property (1- (point)) 'zerostack-url) "plot.png"))
   (should (equal (get-text-property (point) 'zerostack-url) "https://example.com"))))

(ert-deftest zerostack-remote-files-and-links-stay-on-origin-host ()
  (zerostack-test--with-buffer
   (setq zerostack--host "lab" zerostack--cwd "/repo/sub/" default-directory "/ssh:lab:/repo/sub/")
   (let (file web item attachment)
     (cl-letf (((symbol-function 'find-file) (lambda (name &rest _) (setq file name)))
               ((symbol-function 'browse-url) (lambda (url &rest _) (setq web url)))
               ((symbol-function 'zerostack-board--open-session) (lambda (child) (setq item child)))
               ((symbol-function 'zerostack--send-command) (lambda (_ &rest args) (setq attachment args))))
        (dolist (case '(("../src/lib.rs#L1" . "/ssh:lab:/repo/src/lib.rs")
                        ("/tmp/foo.txt" . "/ssh:lab:/tmp/foo.txt")
                        ("file:///tmp/one%20two.txt" . "/ssh:lab:/tmp/one two.txt")
                        ("file:///tmp/plot.png" . "/ssh:lab:/tmp/plot.png")))
         (zerostack--open-remote-link (car case))
         (should (equal file (cdr case))))
       (should-error (zerostack--open-remote-link "file://other/tmp/wrong") :type 'user-error)
       (should-error (zerostack--open-remote-link "/ssh:other:/tmp/wrong") :type 'user-error)
       (zerostack--open-artifact '(:kind tool-output :path "/tmp/out"))
       (should (equal file "/ssh:lab:/tmp/out"))
       (zerostack-add-file "/ssh:lab:/tmp/out")
       (should (equal (plist-get attachment :path) "/tmp/out"))
       (should-error (zerostack-add-file "/ssh:other:/tmp/out") :type 'user-error)
       (dolist (url '("https://example.com" "zerostack-session:child?workspace=/work&socket=/tmp/sock"))
         (let ((inhibit-read-only t))
           (goto-char (point-min)) (insert (propertize "x" 'zerostack-url url)) (backward-char))
         (zerostack-open-url-at-point))
       (should (equal web "https://example.com"))
       (should (equal (plist-get item :host) "lab"))
       (should-not (plist-get item :socket))))))

(ert-deftest zerostack-remote-loopback-link-forwards-and-browses ()
  (zerostack-test--with-buffer
   (setq zerostack--host "lab")
   (let (forwarded opened)
     (cl-letf (((symbol-function 'zerostack--remote-forward)
                (lambda (host port callback)
                  (setq forwarded (list host port))
                  (funcall callback 4567 nil)))
               ((symbol-function 'browse-url)
                (lambda (url &rest _) (setq opened url))))
       (goto-char (point-max))
       (insert (propertize "dev server" 'zerostack-url
                           "http://127.0.0.1:8786/take?x=1#frag"))
       (backward-char)
       (zerostack-open-url-at-point)
       (should (equal forwarded '("lab" 8786)))
       (should (equal opened "http://127.0.0.1:4567/take?x=1#frag"))
       (goto-char (point-max))
       (insert (propertize "tailnet" 'zerostack-url
                           "http://bianca-work.noquiche:8767/x"))
       (backward-char)
       (zerostack-open-url-at-point)
       (should (equal opened "http://bianca-work.noquiche:8767/x"))))))

(ert-deftest zerostack-remote-browser-file-opens-through-sshfs-mount ()
  (zerostack-test--with-buffer
   (setq zerostack--host "lab" zerostack--cwd "/repo/sub/")
   (require 'browse-url)
   (let (sshfs opened file)
     (cl-letf (((symbol-function 'zerostack--remote-link-local-file)
                (lambda (host native)
                  (setq sshfs (list host native))
                  "/tmp/tramp-sshfs.lab/repo/sub/gallery/index.html"))
               ((symbol-function 'browse-url)
                (lambda (url &rest _) (setq opened url)))
               ((symbol-function 'find-file)
                (lambda (name &rest _) (setq file name))))
       (zerostack--open-remote-link "gallery/index.html#leaf")
       (should (equal sshfs '("lab" "/repo/sub/gallery/index.html")))
       (should (equal opened
                      "file:///tmp/tramp-sshfs.lab/repo/sub/gallery/index.html#leaf"))
       (should-not file)
       (zerostack--open-remote-link "gallery/plot.png")
       (should (equal file "/ssh:lab:/repo/sub/gallery/plot.png"))
       (should (equal opened
                      "file:///tmp/tramp-sshfs.lab/repo/sub/gallery/index.html#leaf"))))))

(ert-deftest zerostack-remote-activity-and-archive-inherit-host ()
  (zerostack-test--with-buffer
   (setq zerostack--host "lab" zerostack--cwd "/project/")
   (let (opened)
     (unwind-protect
         (cl-letf (((symbol-function 'pop-to-buffer) (lambda (b &rest _) (push b opened)))
                   ((symbol-function 'zerostack-activity-refresh) #'ignore)
                   ((symbol-function 'zerostack--remote-request)
                    (lambda (host args callback &optional _cwd)
                      (should (equal host "lab"))
                      (should (equal (cadr args) "/old.json"))
                      (funcall callback "()" nil))))
           (zerostack-open-archive "/old.json")
           (zerostack--open-activity "/tmp/activity")
           (should (equal (buffer-local-value 'zerostack--activity-path (car opened))
                          "/ssh:lab:/tmp/activity"))
           (dolist (b opened)
             (should (equal (buffer-local-value 'zerostack--host b) "lab"))
             (should (equal (buffer-local-value 'default-directory b) "/ssh:lab:/project/"))))
       (mapc #'kill-buffer opened)))))

(ert-deftest zerostack-tracks-display-client-local-time ()
  (let ((original (getenv "TZ")))
    (unwind-protect
        (progn
          (set-time-zone-rule "CET-1CEST,M3.5.0,M10.5.0/3")
          (should (equal (zerostack-board--track-time "2026-12-28T11:22:23.987841082Z")
                         "2026-12-28 12:22 CET"))
          (should (equal (zerostack-board--track-time "2026-07-01T23:15:00Z")
                         "2026-07-02 01:15 CEST"))
          (should (equal (zerostack-board--track-time nil) "never")))
      (set-time-zone-rule original))))

(ert-deftest zerostack-tracks-only-show-configured-owner-and-retain-stale-findings ()
  (zerostack-test--with-board-buffer
    (let* ((data "[{\"id\":\"id-1\",\"title\":\"Review\",\"status\":\"completed\",\"unread\":true,\"history\":[{\"text\":\"First\\nsecond\"}],\"sessions\":[\"abc\"]}]")
           (machine (make-zerostack-machine :host "lab" :error "offline"
                                           :snapshot `(zerostack-board :tracks-json ,data
                                                       :loose-workspaces ((:path "/lab" :sessions ((:id "abc" :title "Source" :cwd "/lab")))))))
           (zerostack-board--machines (list machine))
           (zerostack-board--snapshot '(zerostack-board :agent-host "lab" :tracks-json "[{\"title\":\"Wrong local\"}]"))
           received link)
      (zerostack-board--render zerostack-board--snapshot)
      (should (string-match-p "unreachable · stale" (buffer-string)))
      (should-not (string-match-p "Wrong local" (buffer-string)))
      (goto-char (point-min)) (search-forward "First second") (backward-char)
      (should (equal (plist-get (zerostack-board--item-at-point) :host) "lab"))
      (cl-letf (((symbol-function 'zerostack--agent-host) (lambda () "lab"))
                ((symbol-function 'zerostack--remote-request)
                 (lambda (host args _callback &optional _cwd) (setq received (cons host args))))
                ((symbol-function 'zerostack-board--open-session) (lambda (item) (setq link item)))
                ((symbol-function 'completing-read) (lambda (&rest _) "dismiss")))
        (zerostack-board-track-action)
        (should (equal received '("lab" "--on-agent-host" "track" "dismiss" "id-1")))
        (unwind-protect
            (progn
              (zerostack-board-open-at-point)
              (with-current-buffer "*zerostack track*"
                (goto-char (point-min)) (search-forward "Source") (backward-char)
                (push-button)
                (should (equal (plist-get link :host) "lab"))
                (should (equal (plist-get link :id) "abc"))))
          (when (get-buffer "*zerostack track*") (kill-buffer "*zerostack track*"))))
      (setf (zerostack-machine-snapshot machine) nil)
      (zerostack-board--render zerostack-board--snapshot)
      (should-not (string-match-p "Wrong local\\|First second" (buffer-string))))))

(ert-deftest zerostack-tracks-permission-shows-the-complete-draft ()
  (zerostack-test--with-buffer
    (let ((draft (json-serialize (list :at "2h" :instructions
                                       (concat (make-string 160 ?a) " https://example.org/review/1")))))
      (zerostack--handle-event `(:type permission-request :request 2 :tool "track_propose" :input ,draft))
      (should (string-match-p (regexp-quote (concat "Send to personal agent: " draft)) (buffer-string)))
      (zerostack--handle-event '(:type permission-answered :request 2))
      (should-not (string-match-p "Send to personal agent:" (buffer-string))))))

(ert-deftest zerostack-tracks-no-manual-creation-ui ()
  (should-not (lookup-key zerostack-mode-map (kbd "C-c C-t")))
  (zerostack-test--with-board-buffer
    (zerostack-board--render '(zerostack-board :tracks-json "[]"))
    (should-not (string-match-p "T new" (buffer-string)))
    (should-not (eq (key-binding (kbd "T")) 'zerostack-track-create))))

(ert-deftest zerostack-tracks-relay-uses-local-router-and-correlated-receipt ()
  (zerostack-test--with-buffer
    (let ((zerostack--session "source") (zerostack--host "lab")
          (payload "{\"id\":\"id\",\"session\":\"source\",\"fields\":{\"instructions\":\"'foo'\\n--flag\"}}")
          request callback retry sent)
      (setq zerostack--send-function (lambda (line) (push (zerostack-test--decode-line line) sent)))
      (cl-letf (((symbol-function 'zerostack--remote-request)
                 (lambda (host args cb &optional _cwd stdin)
                   (setq callback cb request (list host args stdin))))
                ((symbol-function 'zerostack-board--refresh-if-visible) #'ignore)
                ((symbol-function 'zerostack--retry-handoffs) (lambda (reason) (setq retry reason))))
        (let ((event `(:type track-handoff :session "source" :id "id" :host "untrusted" :proposal ,payload)))
          (should-error (zerostack--handle-event (plist-put (copy-sequence event) :session "different")))
          (should-not request)
          (zerostack--handle-event event)
          (should (equal request `(nil ("track-handoff" "relay" "source" "--source=lab") ,payload)))
          (funcall callback "" "offline")
          (should (equal retry "offline"))
          (should-not sent)
          (zerostack--handle-event event)
          (funcall callback "{\"session\":\"source\",\"track_id\":\"another\"}" nil)
          (should-not sent)
          (zerostack--handle-event event)
          (funcall callback "{\"session\":\"source\",\"track_id\":\"id\"}" nil)
          (should (equal (caar sent) 'track-ack))
          (should (equal (plist-get (cdar sent) :id) "id"))
          (should-not zerostack--handoffs-in-flight))))))

(ert-deftest zerostack-tracks-origin-opens-the-coding-host-not-the-owner ()
  (zerostack-test--with-board-buffer
    (let ((zerostack-board--machines
           (mapcar (lambda (host)
                     (make-zerostack-machine :host host :snapshot
                                             `(zerostack-board :loose-workspaces
                                               ((:path "/proj" :sessions ((:id "abc" :title ,host :cwd "/proj")))))))
                   '("agent" "coding")))
          link)
      (unwind-protect
          (cl-letf (((symbol-function 'zerostack-board--open-session) (lambda (item) (setq link item))))
            (zerostack-board--track-details '(:host "agent" :track (:origin (:host "coding" :session "abc"))))
            (with-current-buffer "*zerostack track*"
              (goto-char (point-min)) (search-forward "coding · abc") (backward-char)
              (push-button)
              (should (equal (plist-get link :host) "coding"))))
        (when (get-buffer "*zerostack track*") (kill-buffer "*zerostack track*"))))))

(ert-deftest zerostack-tracks-completed-reminders-stay-until-dismissed ()
  (zerostack-test--with-board-buffer
    (let ((snapshot '(zerostack-board :tracks-json "[{\"status\":\"completed\",\"title\":\"Seen\",\"unread\":false},{\"status\":\"completed\",\"title\":\"Still due\",\"unread\":true}]")))
      (zerostack-board--render snapshot)
      (should-not (string-match-p "Seen" (buffer-string)))
      (should (string-match-p "Still due" (buffer-string)))
      (should (string-match-p "Show 1 completed" (buffer-string)))
      (setq zerostack-board--show-completed t)
      (zerostack-board--render snapshot)
      (should (string-match-p "Seen" (buffer-string))))))

(ert-deftest zerostack-tracks-agent-opens-on-target-host ()
  (zerostack-test--with-board-buffer
    (let (attachment)
      (cl-letf (((symbol-function 'zerostack--agent-host) (lambda () "lab"))
                ((symbol-function 'zerostack--agent-request)
                 (lambda (host args cb)
                   (should (equal host "lab"))
                   (should (equal args '("agent" "start")))
                   (funcall cb '(:session "abc" :socket "/r/sock" :path "/data/agent"))))
                ((symbol-function 'zerostack-connect)
                 (lambda (&rest args) (setq attachment (cons default-directory args)))))
        (zerostack-agent)
        (should (equal attachment '("/ssh:lab:/data/agent/" "/r/sock" "Personal agent" "/data/agent" nil "abc")))))))

(ert-deftest zerostack-tracks-watch-only-announces-new-observations ()
  (let ((zerostack--track-watch-unread nil) (refreshes 0) notices)
    (cl-letf (((symbol-function 'zerostack-board--refresh-if-visible) (lambda () (cl-incf refreshes)))
              ((symbol-function 'message) (lambda (fmt &rest args) (push (apply #'format fmt args) notices))))
      (dolist (time '("first" "first" "next"))
        (zerostack--track-watch-update `((:id "a" :title "Review" :unread t :history ((:at ,time)))
                                         (:id "b" :title "Dismissed" :unread nil))))
      (should (= (length notices) 2))
      (should (string-match-p "Review" (car notices)))
      (should-not (string-match-p "Dismissed" (car notices)))
      (zerostack--track-watch-update nil)
      (should (= refreshes 3))
      (should-not zerostack--track-watch-unread))))

(ert-deftest zerostack-login-board-selects-only-local-configured-hosts ()
  (zerostack-test--with-board-buffer
    (should (eq (key-binding (kbd "l")) #'zerostack-login))
    (should-not (zerostack--login-host))
    (let ((zerostack-board--machines
           (list (make-zerostack-machine :host "lab" :snapshot '(zerostack-board :ssh-hosts ("other")))))
          (inhibit-read-only t) command)
      (insert (propertize "remote row" 'zerostack-machine "lab"))
      (goto-char (point-min))
      (cl-letf (((symbol-function 'completing-read)
                 (lambda (_ choices _pred match _initial _history default)
                   (should match) (should (equal default "lab"))
                   (should (equal choices '("(local)" "lab"))) "lab"))
                ((symbol-function 'make-process)
                 (lambda (&rest args)
                   (setq command (plist-get args :command))
                   (kill-buffer (plist-get args :stderr)))))
        (zerostack--login-worker (zerostack--login-host))
        (should (equal command (list zerostack-command "emacs-remote" "lab" "--" "emacs-login")))))))

(ert-deftest zerostack-login-session-keeps-device-code-out-of-chat ()
  (should (eq (cdr (assoc "login" zerostack--commands)) #'zerostack-login))
  (zerostack-test--with-buffer
    (let* ((chat (current-buffer)) (before (buffer-string))
           (proc (make-pipe-process :name "zs-test-login" :noquery t :buffer chat))
           (url "https://auth.openai.com/codex/device") login opened sent)
      (setq zerostack--process proc zerostack--host "lab")
      (unwind-protect
          (cl-letf (((symbol-function 'pop-to-buffer) (lambda (buf &rest _) (setq login buf)))
                    ((symbol-function 'browse-url) (lambda (link &rest _) (push link opened)))
                    ((symbol-function 'process-send-string)
                     (lambda (p line) (should (eq p proc)) (push (read line) sent))))
            (zerostack-login)
            (should (equal sent '((login :request 1))))
            (zerostack--handle-form '(login :request 1 :servers ("Mock")))
            (with-current-buffer login
              (should (string-match-p "Login on lab" (buffer-string)))
              (should (string-match-p "Mock" (buffer-string)))
              (push-button (point)))
            (should (equal (car sent) '(login :request 1 :provider "openai-codex")))
            (zerostack--handle-form `(login :request 2 :url ,url :code "STALE"))
            (should-not opened)
            (zerostack--handle-form `(login :request 1 :url ,url :code "X-1234"))
            (should (equal opened (list url)))
            (should (with-current-buffer login (string-match-p "X-1234" (buffer-string))))
            (zerostack--handle-form '(login :request 1 :done t))
            (with-current-buffer login
              (should (string-match-p "Signed in" (buffer-string)))
              (should-not (string-match-p "X-1234" (buffer-string))))
            (should (process-live-p proc))
            (should-not (process-get proc 'login-buffer))
            (should (equal before (buffer-string))))
        (when (buffer-live-p login) (kill-buffer login))
        (delete-process proc)))))

(ert-deftest zerostack-login-checks-the-device-site-and-mcp-redirect ()
  (with-temp-buffer
    (zerostack-login-mode)
    (let (opened)
      (cl-letf (((symbol-function 'browse-url) (lambda (link &rest _) (push link opened))))
        (setq zerostack--login-target '(:provider "opencode-go"))
        (dolist (url '("file:///tmp/no" "https://opencode.ai.attacker.test/" "https://opencode.ai@evil.test/"))
          (should-error (zerostack--login-challenge (list :url url :code "ABC-123"))))
        (should-not opened)
        (zerostack--login-challenge '(:url "https://opencode.ai/console/device" :code "1234"))
        (should (equal opened '("https://opencode.ai/console/device")))
        (should-error (zerostack--login-listen "https://example.test/authorize?state=a&redirect_uri=http://other:8970/callback" 8970))
        (should-not zerostack--login-listener)))))

(ert-deftest zerostack-login-relays-only-matching-loopback-callback-and-closes ()
  (with-temp-buffer
    (zerostack-login-mode)
    (let* ((probe (make-network-process :name "zs-port" :host "127.0.0.1" :service t :server t :noquery t))
           (port (process-contact probe :service))
           (url (format "https://example.test/auth?state=match&redirect_uri=http%%3A%%2F%%2F127.0.0.1%%3A%d%%2Fcallback" port))
           (line "GET /callback?code=ok&state=match&iss=https%3A%2F%2Fissuer.test HTTP/1.1")
           (zerostack--login-id 12) (zerostack--login-target '(:server "mock")) sent opened)
      (delete-process probe)
      (setq zerostack--send-function (lambda (text) (push (read text) sent)))
      (cl-letf (((symbol-function 'browse-url) (lambda (link &rest _) (push link opened))))
        (zerostack--login-challenge (list :url url :port port))
        (should-not opened)
        (push-button (point))
        (should (equal opened (list url))))
      (let ((listener zerostack--login-listener))
        (dolist (request (list "GET /callback?code=bad&state=wrong HTTP/1.1" line))
          (should-not sent)
          (should (process-live-p listener))
          (let ((browser (make-network-process :name "zs-browser" :host "127.0.0.1" :service port :noquery t)))
            (process-send-string browser (substring request 0 10))
            (accept-process-output nil 0.02)
            (process-send-string browser (concat (substring request 10) "\r\nCookie: secret\r\n\r\n"))
            (zerostack-test--wait-until (lambda () (not (process-live-p browser))))))
        (should-not (process-live-p listener))
        (should-not zerostack--login-listener)
        (should (equal sent `((login-callback :request 12 :line ,line))))
        (should (eq zerostack--login-stage 'exchanging))
        (should-not (string-match-p "state=match" (buffer-string)))))))

(ert-deftest zerostack-login-closing-a-login-cancels-not-the-session ()
  (zerostack-test--with-buffer
    (let* ((proc (make-pipe-process :name "zs-test-cancel" :noquery t :buffer (current-buffer)))
           (zerostack--process proc) login sent)
      (unwind-protect
          (cl-letf (((symbol-function 'pop-to-buffer) (lambda (buf &rest _) (setq login buf)))
                    ((symbol-function 'process-send-string) (lambda (_ line) (push (read line) sent))))
            (zerostack-mcp-login "lab")
            (should (equal (car sent) '(login :request 1 :server "lab")))
            (kill-buffer login)
            (should (process-live-p proc))
            (should (equal (car sent) '(login-cancel :request 1)))
            (should-not (process-get proc 'login-buffer)))
        (when (buffer-live-p login) (kill-buffer login))
        (delete-process proc)))))

(ert-deftest zerostack-test-notice-render-appends-a-muted-line ()
  (zerostack-test--with-buffer
    (zerostack--handle-event
     '(:type notice-render :turn 1 :replace-from 0
       :lines ((:text "Hindsight memory is configured but off" :face zs-muted))))
    (should (string-prefix-p
             "Hindsight memory is configured but off\n"
             (buffer-string)))
    (should (eq (get-text-property (point-min) 'face) 'zerostack-muted-face))
    (should-not zerostack--thinking)))

(provide 'zerostack-test)

;;; zerostack-test.el ends here
