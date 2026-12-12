// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import sitemap from '@astrojs/sitemap';

export default defineConfig({
  site: 'https://jojin1709.github.io',
  base: '/WinRus',
  integrations: [
    starlight({
      title: 'WinRus',
      description:
        'A hobby x86_64 operating system written from scratch in Rust — window manager, persistent filesystem, Ring-3 user programs and a preemptive scheduler, tested in QEMU.',
      favicon: '/favicon.png',
      social: [{ icon: 'github', label: 'GitHub', href: 'https://github.com/jojin1709/WinRus' }],
      customCss: ['./src/styles/custom.css'],
      head: [
        {
          tag: 'meta',
          attrs: {
            property: 'og:image',
            content: 'https://jojin1709.github.io/WinRus/og.png',
          },
        },
        {
          tag: 'meta',
          attrs: { name: 'twitter:card', content: 'summary_large_image' },
        },
      ],
      sidebar: [
        { label: 'Getting started', slug: 'getting-started' },
        { label: 'User guide', slug: 'user-guide' },
        { label: 'Developer guide', slug: 'developer-guide' },
        { label: 'Roadmap', slug: 'roadmap' },
        { label: 'Limitations & FAQ', slug: 'limitations' },
        { label: 'Licence', slug: 'license' },
        { label: 'Credits', slug: 'credits' },
      ],
    }),
    sitemap(),
  ],
});
