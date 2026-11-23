-- DPES-1105: chat PR delivery on for every install, including installs that switched it off.
--
-- Why this overwrites stored values. Migration 0043 added `chat_pr_delivery DEFAULT 0`, and
-- migration 0039 inserts the one settings row before that. So a fresh install and an existing
-- install that the user switched off hold the same 0 in the column, and the database cannot tell
-- them apart. The user chose to turn PR delivery on for every install, including an explicit
-- "off". That value cannot be recovered afterwards. The user approved this overwrite.
--
-- Runs once. After it, a user who switches PR delivery off in Settings keeps it off: this file is
-- not run again, and the settings patch is the only writer after that.
--
-- No table rebuild, unlike 0077. The column keeps its DEFAULT 0 because only migration 0039
-- inserts the settings row, and it runs before this one. So a fresh install gets 1 from the
-- UPDATE below, and no later insert needs the default.
--
-- PR delivery still needs the user's word for every task. The envelope adds PullRequest only for a
-- pull-request project with this switch on, and `autonomy_check` refuses a PullRequest task on its
-- own.

UPDATE orchestrator_settings SET chat_pr_delivery = 1;
