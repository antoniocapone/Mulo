//! Mulo lets machines on a local network share computing power for neural
//! networks. `docs/architecture.md` follows one job through these modules.

// What a job is.
pub mod gpu_memory;
pub mod job;
pub mod job_settings;
pub mod libraries;
pub mod new_job;
pub mod quantity;
pub mod results;
pub mod store;

// What its scripts print.
pub mod drawing;
pub mod last_lines;
pub mod pen;
pub mod screen;
pub mod terminal;
pub mod watching;

// Lending this machine.
pub mod asking;
pub mod availability;
pub mod awake;
pub mod backup;
pub mod debts;
pub mod load;
pub mod machine;
pub mod merit;
pub mod power;
pub mod queue;
pub mod ranking;
pub mod runner;
pub mod running;
pub mod settings;
pub mod statistics;
pub mod worker;

// Using other machines.
pub mod best;
pub mod candidates;
pub mod cleaning;
pub mod diary;
pub mod dispatcher;
pub mod experience;
pub mod forecast;
pub mod inputs;
pub mod jobs;
pub mod log;
pub mod mapping;
pub mod metrics;
pub mod moving;
pub mod naming;
pub mod notes;
pub mod offers;
pub mod precedence;
pub mod price;
pub mod progress;
pub mod receipt;
pub mod recipe;
pub mod reduce;
pub mod rehearsal;
pub mod reporter;
pub mod requester;
pub mod round;
pub mod saving;
pub mod scheduler;
pub mod submit;
pub mod tally;
pub mod team;
pub mod training;
pub mod units;

// Going on with a job while its requester is away.
pub mod awaited;
pub mod catching_up;
pub mod chains;
pub mod collecting;
pub mod entrusting;
pub mod errands;
pub mod keepers;
pub mod leaving;

// Checking what they did.
pub mod audit;
pub mod compare;
pub mod text;
pub mod verify;

// Putting it all together.
pub mod commands;
pub mod control;
pub mod desktop;
pub mod files;
pub mod install;
pub mod ledger;
pub mod net;
pub mod node;
pub mod notebook;
pub mod notifications;
pub mod own_command;
pub mod page;
pub mod prepare;
pub mod status;
pub mod windows;
