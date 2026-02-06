import { useState, useEffect } from 'react';
import { Link, useLocation } from 'react-router-dom';
import {
  LayoutDashboard,
  Droplets,
  Grid3X3,
  ArrowRightLeft,
  Settings,
  Wallet,
  LogOut,
  Menu,
  X,
} from 'lucide-react';
import { Button, ConnectionStatus } from '@/components/common';
import { useAuthStore } from '@/stores';
import { formatAddress, cn } from '@/lib/utils';
import type { ReactNode } from 'react';

interface LayoutProps {
  children: ReactNode;
}

const navigation = [
  { name: 'Dashboard', href: '/', icon: LayoutDashboard },
  { name: 'LP Positions', href: '/lp', icon: Droplets },
  { name: 'Grid Trading', href: '/grid', icon: Grid3X3 },
  { name: 'Arbitrage', href: '/arb', icon: ArrowRightLeft },
  { name: 'Settings', href: '/settings', icon: Settings },
];

export function Layout({ children }: LayoutProps) {
  const location = useLocation();
  const { user, isAuthenticated, disconnect } = useAuthStore();
  const [mobileMenuOpen, setMobileMenuOpen] = useState(false);

  // Close mobile menu when route changes
  useEffect(() => {
    setMobileMenuOpen(false);
  }, [location.pathname]);

  // Prevent body scroll when mobile menu is open
  useEffect(() => {
    if (mobileMenuOpen) {
      document.body.style.overflow = 'hidden';
    } else {
      document.body.style.overflow = '';
    }
    return () => {
      document.body.style.overflow = '';
    };
  }, [mobileMenuOpen]);

  const SidebarContent = () => (
    <>
      {/* Logo */}
      <div className="flex h-16 items-center justify-between border-b px-6">
        <div className="flex items-center gap-2">
          <Droplets className="h-6 w-6 text-[hsl(var(--primary))]" />
          <span className="text-xl font-bold">flowpilot</span>
        </div>
        {/* Close button - mobile only */}
        <button
          className="md:hidden rounded-md p-1 hover:bg-[hsl(var(--accent))]"
          onClick={() => setMobileMenuOpen(false)}
          aria-label="Close menu"
        >
          <X className="h-5 w-5" />
        </button>
      </div>

      {/* Navigation */}
      <nav className="flex-1 space-y-1 px-3 py-4" role="navigation" aria-label="Main navigation">
        {navigation.map((item) => {
          const isActive = location.pathname === item.href;
          return (
            <Link
              key={item.name}
              to={item.href}
              className={cn(
                'flex items-center gap-3 rounded-lg px-3 py-2 text-sm font-medium transition-colors',
                isActive
                  ? 'bg-[hsl(var(--primary))] text-[hsl(var(--primary-foreground))]'
                  : 'text-[hsl(var(--muted-foreground))] hover:bg-[hsl(var(--accent))] hover:text-[hsl(var(--accent-foreground))]'
              )}
              aria-current={isActive ? 'page' : undefined}
              onClick={() => setMobileMenuOpen(false)}
            >
              <item.icon className="h-4 w-4" aria-hidden="true" />
              {item.name}
            </Link>
          );
        })}
      </nav>

      {/* Connection status */}
      <div className="px-4 py-2">
        <ConnectionStatus />
      </div>

      {/* User section */}
      <div className="border-t p-4">
        {isAuthenticated && user ? (
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2">
              <div className="flex h-8 w-8 items-center justify-center rounded-full bg-[hsl(var(--primary))]">
                <Wallet className="h-4 w-4 text-[hsl(var(--primary-foreground))]" />
              </div>
              <span className="text-sm font-medium">
                {formatAddress(user.wallet_address)}
              </span>
            </div>
            <Button size="sm" variant="ghost" onClick={() => disconnect()} aria-label="Disconnect wallet">
              <LogOut className="h-4 w-4" aria-hidden="true" />
            </Button>
          </div>
        ) : (
          <Button className="w-full" size="sm">
            <Wallet className="mr-2 h-4 w-4" aria-hidden="true" />
            Connect Wallet
          </Button>
        )}
      </div>
    </>
  );

  return (
    <div className="flex min-h-screen">
      {/* Skip to main content link */}
      <a
        href="#main-content"
        className="sr-only focus:not-sr-only focus:absolute focus:left-4 focus:top-4 focus:z-50 focus:rounded-md focus:bg-[hsl(var(--primary))] focus:px-4 focus:py-2 focus:text-[hsl(var(--primary-foreground))]"
      >
        Skip to main content
      </a>

      {/* Mobile header */}
      <header className="fixed left-0 right-0 top-0 z-30 flex h-16 items-center justify-between border-b bg-[hsl(var(--card))] px-4 md:hidden">
        <div className="flex items-center gap-2">
          <Droplets className="h-6 w-6 text-[hsl(var(--primary))]" />
          <span className="text-xl font-bold">flowpilot</span>
        </div>
        <button
          className="rounded-md p-2 hover:bg-[hsl(var(--accent))]"
          onClick={() => setMobileMenuOpen(true)}
          aria-label="Open menu"
          aria-expanded={mobileMenuOpen}
        >
          <Menu className="h-6 w-6" />
        </button>
      </header>

      {/* Mobile menu overlay */}
      {mobileMenuOpen && (
        <div
          className="fixed inset-0 z-40 bg-black/50 md:hidden"
          onClick={() => setMobileMenuOpen(false)}
          aria-hidden="true"
        />
      )}

      {/* Mobile sidebar */}
      <aside
        className={cn(
          'fixed left-0 top-0 z-50 h-screen w-64 transform border-r bg-[hsl(var(--card))] transition-transform duration-200 ease-in-out md:hidden',
          mobileMenuOpen ? 'translate-x-0' : '-translate-x-full'
        )}
        role="complementary"
        aria-label="Mobile sidebar"
      >
        <div className="flex h-full flex-col">
          <SidebarContent />
        </div>
      </aside>

      {/* Desktop sidebar - hidden on mobile */}
      <aside
        className="fixed left-0 top-0 z-40 hidden h-screen w-64 border-r bg-[hsl(var(--card))] md:block"
        role="complementary"
        aria-label="Sidebar"
      >
        <div className="flex h-full flex-col">
          <SidebarContent />
        </div>
      </aside>

      {/* Main content */}
      <main id="main-content" className="flex-1 pt-16 md:ml-64 md:pt-0" role="main">
        <div className="p-4 md:p-8">{children}</div>
      </main>
    </div>
  );
}
