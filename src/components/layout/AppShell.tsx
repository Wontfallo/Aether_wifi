import { type ReactNode } from "react";
import { Sidebar } from "./Sidebar";
import { TopTelemetryBar } from "./TopTelemetryBar";

interface AppShellProps {
    children: ReactNode;
}

export function AppShell({ children }: AppShellProps) {
    return (
        <div className="flex h-screen w-screen bg-surface-0 text-foreground overflow-hidden">
            <Sidebar />

            <div className="flex-1 flex flex-col min-w-0 min-h-0">
                <TopTelemetryBar />

                <main className="flex-1 min-h-0 overflow-y-auto px-4 py-4 md:px-6 md:py-5 lg:px-7">
                    <div className="h-full min-h-0 max-w-[1600px] mx-auto flex flex-col">
                        {children}
                    </div>
                </main>
            </div>
        </div>
    );
}
