# Agent context transfer

Cloud launches can include approved agent context from `~/agent-canonical`.
The daemon sends `AGENTS.md` when it is a safe, regular UTF-8 file under the
canonical root. It also includes assets from a skill under that root only when
the task objective starts with that skill's `/name`.

The daemon excludes hidden paths, caches, symlinks, non-regular files,
credential-like names, unsupported file types, and non-UTF-8 files. Context is
limited to 4 MiB overall, with separate bounds for instructions and skill
assets. Unsafe paths, exceeded limits, and secret-pattern matches refuse the
launch without including sensitive content in the refusal.

The context is stored as the final `agent-context.json` member in both source
bundle and GitHub-reference archives. If neither approved instructions nor an
invoked canonical skill is available, the archive format is unchanged and the
member is omitted. The task and source digests retain their existing meaning;
the archive digest binds the context bytes.
