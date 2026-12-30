crates/core-agents/src/tools/system/
====================================

Read-only tools over the app's own system features (task T1.7). They call
only the listing and planning functions the app's pages call; nothing in this
folder changes the system (the change tools are in change/).

  mod.rs          register(), the shared spec and result helpers
  source.rs       SystemSource (the Windows calls, behind a trait) and
                  LiveSource (the real one)
  (argument parsing is ../args.rs, shared with the other tool modules)
  format.rs       sizes, plurals, cutting long texts
  overview.rs     system_overview
  startup.rs      system_startup_list     (limit)
  services.rs     system_services_list    (filter, limit)
  processes.rs    system_processes_list   (sortBy, limit)
  cleaner.rs      system_cleaner_scan     (categories)
  debloat.rs      system_debloat_state    (category, limit, includeDescriptions)
  disk_health.rs  system_disk_health
  fake.rs         the fake SystemSource the unit tests use
  change/         the Change-tier system tools (startup, services, clean,
                  debloat, power plan, restore point); see change/README.txt

Live tests against the real system: crates/core-agents/tests/system_live.rs.
