import type { EmailSettings, EmailView, MailgunRegion, SmtpSecurity } from '../../lib/sw/api';

export const SMTP_PRESETS = {
  gmail: { label: 'Gmail', host: 'smtp.gmail.com', port: 465, security: 'tls', help: 'https://support.google.com/mail/answer/185833' },
  icloud: { label: 'iCloud', host: 'smtp.mail.me.com', port: 587, security: 'start_tls', help: 'https://support.apple.com/en-us/102654' },
  fastmail: { label: 'Fastmail', host: 'smtp.fastmail.com', port: 465, security: 'tls', help: 'https://www.fastmail.com/help/articles/360058752854/app-passwords/' },
} as const;

export const MAIL_SERVICES = { resend: 'Resend', postmark: 'Postmark', mailgun: 'Mailgun' } as const;

export type EmailDraft = {
  mode: 'smtp' | 'service';
  provider: keyof typeof SMTP_PRESETS | 'other';
  host: string;
  port: number | undefined;
  security: SmtpSecurity;
  account: string;
  password: string;
  smtpTo: string;
  service: keyof typeof MAIL_SERVICES;
  apiKey: string;
  from: string;
  to: string;
  domain: string;
  region: MailgunRegion;
};

export function emptyEmail(): EmailDraft {
  return {
    mode: 'smtp', provider: 'gmail', host: '', port: 465, security: 'tls', account: '', password: '', smtpTo: '',
    service: 'resend', apiKey: '', from: '', to: '', domain: '', region: 'us',
  };
}

export function editEmail(saved: EmailView): EmailDraft {
  const draft = emptyEmail();
  if (saved.method === 'smtp') {
    return {
      ...draft, provider: 'other', host: saved.host, port: saved.port, security: saved.security,
      account: saved.account, smtpTo: saved.to ?? '',
    };
  }
  return {
    ...draft, mode: 'service', service: saved.method, from: saved.from, to: saved.to,
    ...(saved.method === 'mailgun' ? { domain: saved.domain, region: saved.region } : {}),
  };
}

export function canKeepEmailCredential(draft: EmailDraft, saved?: EmailView | null): boolean {
  if (!saved?.credential_set) return false;
  if (draft.mode === 'service') return saved.method === draft.service;
  const smtp = draft.provider === 'other' ? draft : SMTP_PRESETS[draft.provider];
  return saved.method === 'smtp' && saved.host === smtp.host.trim() && saved.port === smtp.port && saved.account === draft.account.trim();
}

export function emailDetails(saved: EmailView): [string, string][] {
  const credential = saved.credential_set ? 'Set' : 'Not set';
  if (saved.method === 'smtp') {
    return [
      ['Send using', 'SMTP'], ['Host', saved.host], ['Port', String(saved.port)],
      ['Security', saved.security === 'tls' ? 'TLS' : 'STARTTLS'],
      ['Account', saved.account], ['To', saved.to ?? saved.account], ['App password', credential],
    ];
  }
  const rows: [string, string][] = [
    ['Service', MAIL_SERVICES[saved.method]], ['From', saved.from], ['To', saved.to], ['API key', credential],
  ];
  if (saved.method === 'mailgun') rows.push(['Sending domain', saved.domain], ['Region', saved.region.toUpperCase()]);
  return rows;
}

const emailAddress = (value: string) => /^[^\s<>@]+@[^\s<>@]+$/.test(value.trim());

export function emailProblem(draft: EmailDraft, saved?: EmailView | null): string | null {
  const keepsCredential = canKeepEmailCredential(draft, saved);
  if (draft.mode === 'smtp') {
    if (draft.provider === 'other') {
      if (!draft.host.trim()) return 'Enter the SMTP host.';
      if (!draft.port || !Number.isInteger(draft.port) || draft.port < 1 || draft.port > 65535) return 'Enter an SMTP port from 1 to 65535.';
    }
    if (!emailAddress(draft.account)) return 'Enter the account email address.';
    if (!draft.password && !keepsCredential) return 'Enter the app password.';
    if (draft.smtpTo.trim() && !emailAddress(draft.smtpTo)) return 'Enter a valid To address.';
    return null;
  }
  if ((!draft.apiKey && !keepsCredential) || /[^\x21-\x7e]/.test(draft.apiKey)) return 'Enter the API key without spaces or line breaks.';
  if (!emailAddress(draft.from)) return 'Enter a From address on your verified domain.';
  if (!emailAddress(draft.to)) return 'Enter a valid To address.';
  if (draft.service === 'mailgun' && !draft.domain.trim()) return 'Enter the Mailgun sending domain.';
  return null;
}

export function emailSettings(draft: EmailDraft): EmailSettings {
  if (draft.mode === 'smtp') {
    const smtp = draft.provider === 'other' ? draft : SMTP_PRESETS[draft.provider];
    const to = draft.smtpTo.trim();
    return {
      method: 'smtp', host: smtp.host.trim(), port: smtp.port ?? 0, security: smtp.security,
      account: draft.account.trim(), ...(draft.password ? { app_password: draft.password } : {}),
      ...(to ? { to } : {}),
    };
  }
  const fields = { ...(draft.apiKey ? { api_key: draft.apiKey } : {}), from: draft.from.trim(), to: draft.to.trim() };
  return draft.service === 'mailgun'
    ? { method: 'mailgun', ...fields, domain: draft.domain.trim(), region: draft.region }
    : { method: draft.service, ...fields };
}
