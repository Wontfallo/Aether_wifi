import { Component, type ErrorInfo, type ReactNode } from "react";
import { AlertTriangle, RotateCcw } from "lucide-react";

interface Props {
    children: ReactNode;
}

interface State {
    error: Error | null;
}

export class ErrorBoundary extends Component<Props, State> {
    state: State = { error: null };

    static getDerivedStateFromError(error: Error): State {
        return { error };
    }

    componentDidCatch(error: Error, info: ErrorInfo) {
        console.error("[Aether ErrorBoundary]", error, info);
    }

    render() {
        if (this.state.error) {
            return (
                <div className="h-full flex items-center justify-center p-8">
                    <div className="panel max-w-md w-full p-6 border-danger/40">
                        <div className="flex items-center gap-3 text-danger mb-3">
                            <AlertTriangle className="w-5 h-5 shrink-0" />
                            <h2 className="font-display text-base font-semibold tracking-tight text-foreground">
                                View Encountered an Error
                            </h2>
                        </div>
                        <p className="font-mono text-xs text-muted-foreground bg-surface-0 border border-border rounded-md p-3 mb-4 break-words">
                            {this.state.error.message}
                        </p>
                        <button
                            type="button"
                            onClick={() => this.setState({ error: null })}
                            className="inline-flex items-center gap-2 px-3.5 py-2 rounded-md text-xs font-medium bg-surface-2 hover:bg-surface-3 border border-border-strong text-foreground transition-colors cursor-pointer"
                        >
                            <RotateCcw className="w-3.5 h-3.5" />
                            Reload View
                        </button>
                    </div>
                </div>
            );
        }

        return this.props.children;
    }
}
