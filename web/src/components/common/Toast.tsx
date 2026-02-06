import { useEffect, useState, useCallback, type ReactNode } from 'react';
import { X, AlertCircle, CheckCircle, AlertTriangle, Info } from 'lucide-react';
import { cn } from '@/lib/utils';
import { ToastContext, type Toast, type ToastType } from '@/hooks/useToast';

interface ToastProviderProps {
  children: ReactNode;
}

export function ToastProvider({ children }: ToastProviderProps) {
  const [toasts, setToasts] = useState<Toast[]>([]);

  const addToast = useCallback((toast: Omit<Toast, 'id'>) => {
    const id = `toast-${Date.now()}-${Math.random().toString(36).substr(2, 9)}`;
    setToasts((prev) => [...prev, { ...toast, id }]);
  }, []);

  const removeToast = useCallback((id: string) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  return (
    <ToastContext.Provider value={{ toasts, addToast, removeToast }}>
      {children}
      <ToastContainer toasts={toasts} removeToast={removeToast} />
    </ToastContext.Provider>
  );
}

interface ToastContainerProps {
  toasts: Toast[];
  removeToast: (id: string) => void;
}

function ToastContainer({ toasts, removeToast }: ToastContainerProps) {
  return (
    <div className="fixed bottom-4 right-4 z-50 flex flex-col gap-2">
      {toasts.map((toast) => (
        <ToastItem key={toast.id} toast={toast} onDismiss={() => removeToast(toast.id)} />
      ))}
    </div>
  );
}

const toastConfig: Record<ToastType, { icon: typeof AlertCircle; color: string; bgColor: string }> = {
  success: {
    icon: CheckCircle,
    color: 'text-green-400',
    bgColor: 'border-green-500/30 bg-green-500/10',
  },
  error: {
    icon: AlertCircle,
    color: 'text-red-400',
    bgColor: 'border-red-500/30 bg-red-500/10',
  },
  warning: {
    icon: AlertTriangle,
    color: 'text-yellow-400',
    bgColor: 'border-yellow-500/30 bg-yellow-500/10',
  },
  info: {
    icon: Info,
    color: 'text-blue-400',
    bgColor: 'border-blue-500/30 bg-blue-500/10',
  },
};

interface ToastItemProps {
  toast: Toast;
  onDismiss: () => void;
}

function ToastItem({ toast, onDismiss }: ToastItemProps) {
  const { icon: Icon, color, bgColor } = toastConfig[toast.type];
  const duration = toast.duration ?? 5000;

  useEffect(() => {
    if (duration > 0) {
      const timer = setTimeout(onDismiss, duration);
      return () => clearTimeout(timer);
    }
  }, [duration, onDismiss]);

  return (
    <div
      className={cn(
        'flex items-start gap-3 rounded-lg border p-4 shadow-lg',
        'animate-in slide-in-from-right-full duration-300',
        'min-w-[320px] max-w-[420px]',
        'bg-[hsl(var(--card))]',
        bgColor
      )}
      role="alert"
    >
      <Icon className={cn('h-5 w-5 flex-shrink-0', color)} aria-hidden="true" />
      <div className="flex-1 min-w-0">
        <p className={cn('font-medium', color)}>{toast.title}</p>
        {toast.message && (
          <p className="mt-1 text-sm text-[hsl(var(--muted-foreground))]">{toast.message}</p>
        )}
      </div>
      <button
        onClick={onDismiss}
        className="flex-shrink-0 text-[hsl(var(--muted-foreground))] hover:text-[hsl(var(--foreground))] transition-colors"
        aria-label="Dismiss"
      >
        <X className="h-4 w-4" aria-hidden="true" />
      </button>
    </div>
  );
}
