crates/core-agents/src/tools/system/change/
===========================================

System change tools (task T4.5): Change tier, previewed plans the user
allows, undo through the app's own backups, administrator steps in the
elevated helper. Planning only reads; every handler re-reads the live state
and refuses with "This changed since you approved it" when it differs from
the "before" state stored in the step.

  mod.rs            SystemChangeEnv (the app's data folder), SystemActions
                    (every Windows call, behind a trait) and LiveActions,
                    register_changes(), shared helpers
  startup.rs        system_startup_set     -> system.startup_set
  services.rs       system_service_set     -> system.service_start_type,
                                              system.service_control
  clean.rs          system_clean           -> system.clean
  debloat.rs        system_debloat_apply   -> system.debloat_apply
  power.rs          system_power_plan_set  -> system.power_plan_set
  restore_point.rs  system_restore_point   -> system.restore_point
  fake.rs           the fake SystemActions the unit tests use (no Windows
                    calls; nothing real is changed by any test)
