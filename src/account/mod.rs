//! Accounts and sign-in: email codes and sessions, TIN claims and staff
//! review, app and agent sign-in (OAuth, MCP), and the account site's pages
//! and form posts. See `docs/accounts.md`.

pub mod access;
pub mod accounts;
pub mod admin;
pub mod agents;
pub mod app_sign_in;
pub mod assets;
pub mod changes_mail;
pub mod claims;
pub mod client_letter;
pub mod client_list;
pub mod client_notes;
pub mod clients;
pub mod cor;
pub mod covers;
pub mod deletion;
pub mod firm_name;
pub mod firm_questions;
pub mod firms;
pub mod guard;
pub mod handoff;
pub mod letter_words;
pub mod mail;
pub mod managed;
pub mod mcp;
pub mod notice;
pub mod oauth;
pub mod pages;
pub mod person;
pub mod pin_reset;
pub mod profile_details;
pub mod profile_forms;
pub mod profile_news;
pub mod roles;
pub mod seed;
pub mod ses;
pub mod sharing;
pub mod staff;
pub mod suggestions;
pub mod tin;
pub mod tin_check;
pub mod tin_claims_api;
pub mod verify;
pub mod web;
pub mod year_facts;
