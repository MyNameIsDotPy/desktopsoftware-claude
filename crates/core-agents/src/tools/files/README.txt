crates/core-agents/src/tools/files/
===================================

File and folder tools (docs/agents/tools.md, "Files and folders").

  mod.rs     register(), shared helpers: argument parsing, the walker that
             checks every entry with the path policy, free names
  read.rs    Read tools: files_list, files_search, files_stat,
             files_read_text, files_largest, files_duplicates
  plan.rs    Change tools: files_move, files_mkdir, files_rename,
             files_recycle (planning only, never changes anything)
  sort.rs    files_sort: rules byType, byDate, byExtension
  steps.rs   step handlers files.move, files.mkdir, files.rename,
             files.recycle (run and undo, for the executor)
  os.rs      Windows calls: moves that never overwrite, local dates
  onedrive.rs the registered OneDrive folders (HKCU OneDrive Accounts
             UserFolder), behind a trait tests fake
  tests.rs   tests in temp roots
