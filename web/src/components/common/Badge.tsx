import { cn } from '@/lib/utils';
import type { ReactNode } from 'react';

interface BadgeProps {
  variant?: 'default' | 'success' | 'warning' | 'destructive' | 'outline';
  children: ReactNode;
  className?: string;
}

const variants = {
  default: 'bg-[hsl(var(--primary))] text-[hsl(var(--primary-foreground))]',
  success: 'bg-green-500/20 text-green-400 border-green-500/30',
  warning: 'bg-yellow-500/20 text-yellow-400 border-yellow-500/30',
  destructive: 'bg-red-500/20 text-red-400 border-red-500/30',
  outline: 'border bg-transparent text-[hsl(var(--foreground))]',
};

export function Badge({ variant = 'default', children, className }: BadgeProps) {
  return (
    <span
      className={cn(
        'inline-flex items-center rounded-full border px-2.5 py-0.5 text-xs font-semibold transition-colors',
        variants[variant],
        className
      )}
    >
      {children}
    </span>
  );
}
