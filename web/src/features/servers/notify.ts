import { useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";

/** Reports a failed action as an error toast that carries the request id. */
export function useFailureToast(): (title: string, error: unknown) => void {
	const { toast } = useToast();
	return (title, error) => {
		const described = describeError(error);
		toast({ title, description: described.message, tone: "error", ...(described.requestId ? { copyText: described.requestId } : {}) });
	};
}
